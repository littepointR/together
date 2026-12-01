// SPDX-License-Identifier: GPL-3.0-only

//! 任务切换器低帧率屏幕缩略图缩放、JPEG 压缩与预乘 BGRA 解码。

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageFormat, RgbImage};

use crate::VideoError;

/// 单条 `VideoThumbnail`（`0x1408`）消息允许携带的最大 JPEG 字节数（12 KiB，可直接落入单个可靠帧）。
pub const MAX_THUMBNAIL_BYTES: usize = 12 * 1024;

/// 在保持原始宽高比的前提下，将 `(src_w, src_h)` 等比缩放到不超过 `(max_w, max_h)`。
pub fn fit_dimensions(src_w: u32, src_h: u32, max_w: u16, max_h: u16) -> (u16, u16) {
    let max_w = max_w.max(1);
    let max_h = max_h.max(1);
    if src_w == 0 || src_h == 0 {
        return (max_w, max_h);
    }
    let sx = f64::from(max_w) / f64::from(src_w);
    let sy = f64::from(max_h) / f64::from(src_h);
    let scale = sx.min(sy).min(1.0);
    let w = (f64::from(src_w) * scale).round().clamp(1.0, f64::from(max_w)) as u16;
    let h = (f64::from(src_h) * scale).round().clamp(1.0, f64::from(max_h)) as u16;
    (w, h)
}

fn encode_jpeg_with_quality(rgb: &[u8], width: u16, height: u16, quality: u8) -> Result<Vec<u8>, VideoError> {
    let mut out = Vec::with_capacity(8192);
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode(rgb, u32::from(width), u32::from(height), image::ExtendedColorType::Rgb8)
        .map_err(|e| VideoError::InvalidFrame(format!("encode thumbnail jpeg failed: {e}")))?;
    Ok(out)
}

/// 将 RGB24 原始帧编码为不超过 [`MAX_THUMBNAIL_BYTES`] 的 JPEG 字节流，返回 `(out_w, out_h, jpeg)`。
pub fn encode_rgb24_jpeg(rgb: &[u8], width: u16, height: u16) -> Result<(u16, u16, Vec<u8>), VideoError> {
    if width == 0 || height == 0 {
        return Err(VideoError::InvalidFrame("thumbnail dimensions must be non-zero".into()));
    }
    let expected = usize::from(width) * usize::from(height) * 3;
    if rgb.len() != expected {
        return Err(VideoError::InvalidFrame(format!(
            "thumbnail rgb byte length {} does not match {width}x{height}x3 ({expected})",
            rgb.len()
        )));
    }
    for quality in [65u8, 40u8] {
        let jpeg = encode_jpeg_with_quality(rgb, width, height, quality)?;
        if jpeg.len() <= MAX_THUMBNAIL_BYTES {
            return Ok((width, height, jpeg));
        }
    }
    let img = RgbImage::from_raw(u32::from(width), u32::from(height), rgb.to_vec())
        .ok_or_else(|| VideoError::InvalidFrame("invalid rgb buffer".into()))?;
    let mut w = (width / 2).max(1);
    let mut h = (height / 2).max(1);
    loop {
        let resized = image::imageops::resize(&img, u32::from(w), u32::from(h), FilterType::Triangle);
        let jpeg = encode_jpeg_with_quality(resized.as_raw(), w, h, 40)?;
        if jpeg.len() <= MAX_THUMBNAIL_BYTES || (w <= 32 && h <= 32) {
            if jpeg.len() > MAX_THUMBNAIL_BYTES {
                return Err(VideoError::InvalidFrame(format!(
                    "encoded thumbnail {} bytes exceeds {MAX_THUMBNAIL_BYTES}",
                    jpeg.len()
                )));
            }
            return Ok((w, h, jpeg));
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
}

/// 将 JPEG 缩略图解码为适配 `(max_width, max_height)` 的预乘 BGRA (`0xAARRGGBB`) 像素缓冲。
pub fn decode_jpeg_premul_bgra(
    jpeg: &[u8],
    max_width: u16,
    max_height: u16,
) -> Result<(u16, u16, Vec<u32>), VideoError> {
    if jpeg.is_empty() {
        return Err(VideoError::InvalidFrame("empty thumbnail jpeg".into()));
    }
    let decoded = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
        .map_err(|e| VideoError::InvalidFrame(format!("decode thumbnail jpeg failed: {e}")))?;
    let mut rgb = decoded.to_rgb8();
    let (fit_w, fit_h) = fit_dimensions(rgb.width(), rgb.height(), max_width, max_height);
    if u32::from(fit_w) != rgb.width() || u32::from(fit_h) != rgb.height() {
        rgb = image::imageops::resize(&rgb, u32::from(fit_w), u32::from(fit_h), FilterType::Triangle);
    }
    let w = rgb.width() as u16;
    let h = rgb.height() as u16;
    let mut pixels = Vec::with_capacity(usize::from(w) * usize::from(h));
    for chunk in rgb.as_raw().as_chunks::<3>().0 {
        let r = u32::from(chunk[0]);
        let g = u32::from(chunk[1]);
        let b = u32::from(chunk[2]);
        pixels.push(0xFF00_0000 | (r << 16) | (g << 8) | b);
    }
    Ok((w, h, pixels))
}

/// 生成确定性的低帧率合成 JPEG 缩略图（用于自动化测试及无录屏权限节点的预览回退）。
pub fn synthetic_jpeg_thumbnail(
    max_width: u16,
    max_height: u16,
    frame_index: u64,
) -> Result<(u16, u16, Vec<u8>), VideoError> {
    let (w, h) = fit_dimensions(1920, 1080, max_width, max_height);
    let rgb = together_media::synthetic_rgb24_thumbnail(w, h, frame_index);
    encode_rgb24_jpeg(&rgb, w, h)
}

/// 采集本机主显示器的单帧低分辨率实况 JPEG 缩略图；若未授予录屏权限或平台不支持则安静返回 `Ok(None)`（不触发系统弹窗）。
pub fn capture_live_jpeg_thumbnail(
    display_id: u32,
    max_width: u16,
    max_height: u16,
) -> Result<Option<(u16, u16, Vec<u8>)>, VideoError> {
    if !together_capture::preflight_permission() {
        return Ok(None);
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::{Duration, Instant};
        use together_capture::{CaptureConfig, ScreenCapture};
        use together_media::PixelBuffer;

        let displays = together_capture::list_displays()?;
        let target = if display_id != 0 {
            displays
                .iter()
                .find(|d| d.id == display_id)
                .or_else(|| displays.first())
        } else {
            displays.iter().find(|d| d.is_main).or_else(|| displays.first())
        };
        let Some(display) = target else {
            return Ok(None);
        };
        let (tw, th) = fit_dimensions(display.pixel_width, display.pixel_height, max_width, max_height);
        let even_w = u32::from(tw.max(2)) & !1;
        let even_h = u32::from(th.max(2)) & !1;

        let slot: Arc<(Mutex<Option<PixelBuffer>>, Condvar)> = Arc::new((Mutex::new(None), Condvar::new()));
        let slot_cb = Arc::clone(&slot);
        let cap = ScreenCapture::start(
            CaptureConfig {
                display_id: Some(display.id),
                window_id: None,
                width: Some(even_w),
                height: Some(even_h),
                fps: 15,
                queue_depth: 3,
                show_cursor: true,
                exclude_self: true,
            },
            move |frame| {
                let (lock, cv) = &*slot_cb;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    *guard = Some(frame.buffer);
                    cv.notify_all();
                }
            },
        );
        let cap = match cap {
            Ok(c) => c,
            Err(together_capture::CaptureError::PermissionDenied | together_capture::CaptureError::Unsupported) => {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };

        let deadline = Instant::now() + Duration::from_millis(350);
        let (lock, cv) = &*slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while guard.is_none() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        let pb = guard.take();
        drop(guard);
        cap.stop();

        let Some(pb) = pb else {
            return Ok(None);
        };
        let Some(rgb) = pb.to_rgb24_scaled(tw, th) else {
            return Ok(None);
        };
        Ok(Some(encode_rgb24_jpeg(&rgb, tw, th)?))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (display_id, max_width, max_height);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_dimensions_preserves_aspect_and_clamps_down() {
        assert_eq!(fit_dimensions(1920, 1080, 320, 200), (320, 180));
        assert_eq!(fit_dimensions(1080, 1920, 320, 200), (113, 200));
        assert_eq!(fit_dimensions(200, 120, 320, 200), (200, 120));
    }

    #[test]
    fn encodes_synthetic_and_noisy_frames_within_wire_cap_and_decodes_to_bgra() {
        let synth = together_media::synthetic_rgb24_thumbnail(320, 180, 5);
        let (w, h, jpeg) = encode_rgb24_jpeg(&synth, 320, 180).expect("encode synthetic");
        assert!(jpeg.len() <= MAX_THUMBNAIL_BYTES);
        assert_eq!((w, h), (320, 180));
        let (dw, dh, px) = decode_jpeg_premul_bgra(&jpeg, 320, 200).expect("decode synthetic");
        assert_eq!((dw, dh), (320, 180));
        assert_eq!(px.len(), 320 * 180);
        assert!(px.iter().all(|p| (p >> 24) == 0xFF));

        // 构造极高熵伪随机噪点图触发降质与降采样自适应限制。
        let mut noisy = vec![0u8; 480 * 270 * 3];
        let mut x = 0x1234_5678u32;
        for byte in &mut noisy {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = x as u8;
        }
        let (nw, nh, njpeg) = encode_rgb24_jpeg(&noisy, 480, 270).expect("encode noisy");
        assert!(njpeg.len() <= MAX_THUMBNAIL_BYTES);
        assert!(nw <= 480 && nh <= 270);
    }
}
