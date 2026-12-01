// SPDX-License-Identifier: GPL-3.0-only

//! 跨平台 CPU/DXGI 兼容 NV12 像素帧缓冲与缓冲池（Windows 后端共用，支持 macOS 单元测试直测）。

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

/// CoreVideo `'420v'` / 8-bit 4:2:0 BiPlanar NV12 FourCC 兼容标识。
pub const PIXEL_FORMAT_NV12: u32 = 0x3432_3076;

struct BufferInner {
    width: u32,
    height: u32,
    data: Mutex<Vec<u8>>,
}

/// 持有共享引用计数内存的 NV12（Y + 交错 UV）像素缓冲，在 Windows 上直接对接采集/WMF/D3D11。
#[derive(Clone)]
pub struct Nv12Buffer(Arc<BufferInner>);

impl Nv12Buffer {
    /// 分配指定偶尺寸的 NV12 像素缓冲。
    pub fn new_nv12(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return None;
        }
        let y_len = usize::try_from(width).ok()?.checked_mul(usize::try_from(height).ok()?)?;
        let total = y_len.checked_add(y_len / 2)?;
        Some(Self(Arc::new(BufferInner {
            width,
            height,
            data: Mutex::new(vec![0u8; total]),
        })))
    }

    /// 从带步长（stride）的 Y 平面与交错 UV 平面拷贝构造 NV12 像素缓冲。
    pub fn from_nv12_planes(
        width: u32,
        height: u32,
        y_plane: &[u8],
        y_stride: usize,
        uv_plane: &[u8],
        uv_stride: usize,
    ) -> Option<Self> {
        let w = usize::try_from(width).ok()?;
        let h = usize::try_from(height).ok()?;
        if width == 0 || height == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            return None;
        }
        if y_stride < w || uv_stride < w {
            return None;
        }
        let y_req = y_stride.checked_mul(h - 1)?.checked_add(w)?;
        let uv_rows = h / 2;
        let uv_req = uv_stride.checked_mul(uv_rows - 1)?.checked_add(w)?;
        if y_plane.len() < y_req || uv_plane.len() < uv_req {
            return None;
        }

        let buf = Self::new_nv12(width, height)?;
        {
            let mut guard = buf.0.data.lock().unwrap_or_else(|e| e.into_inner());
            let y_len = w * h;
            let (dst_y, dst_uv) = guard.split_at_mut(y_len);
            for row in 0..h {
                let src = &y_plane[row * y_stride..row * y_stride + w];
                dst_y[row * w..(row + 1) * w].copy_from_slice(src);
            }
            for row in 0..uv_rows {
                let src = &uv_plane[row * uv_stride..row * uv_stride + w];
                dst_uv[row * w..(row + 1) * w].copy_from_slice(src);
            }
        }
        Some(buf)
    }

    /// 将 BGRA32 图像缩放并按 BT.709 VideoRange 转换为紧凑 NV12 像素缓冲。
    pub fn from_bgra32_scaled(
        src_w: u32,
        src_h: u32,
        bgra: &[u8],
        bgra_stride: usize,
        dst_w: u32,
        dst_h: u32,
    ) -> Option<Self> {
        let sw = usize::try_from(src_w).ok()?;
        let sh = usize::try_from(src_h).ok()?;
        let dw = usize::try_from(dst_w).ok()?;
        let dh = usize::try_from(dst_h).ok()?;
        if sw == 0 || sh == 0 || bgra_stride < sw.checked_mul(4)? {
            return None;
        }
        let required = bgra_stride.checked_mul(sh - 1)?.checked_add(sw * 4)?;
        if bgra.len() < required {
            return None;
        }
        let buf = Self::new_nv12(dst_w, dst_h)?;
        {
            let mut guard = buf.0.data.lock().unwrap_or_else(|e| e.into_inner());
            let y_len = dw * dh;
            let (y_plane, uv_plane) = guard.split_at_mut(y_len);
            for y in 0..dh {
                let sy = (y * sh) / dh;
                let row = &bgra[sy * bgra_stride..sy * bgra_stride + sw * 4];
                for x in 0..dw {
                    let sx = (x * sw) / dw;
                    let px = &row[sx * 4..sx * 4 + 4];
                    let b = i32::from(px[0]);
                    let g = i32::from(px[1]);
                    let r = i32::from(px[2]);
                    // BT.709 VideoRange Y: 16 + (47*R + 157*G + 16*B) / 256
                    let luma = (16 * 256 + 47 * r + 157 * g + 16 * b + 128) >> 8;
                    y_plane[y * dw + x] = luma.clamp(16, 235) as u8;
                }
            }
            for y in (0..dh).step_by(2) {
                let sy0 = (y * sh) / dh;
                let sy1 = ((y + 1) * sh) / dh;
                let row0 = &bgra[sy0 * bgra_stride..sy0 * bgra_stride + sw * 4];
                let row1 = &bgra[sy1 * bgra_stride..sy1 * bgra_stride + sw * 4];
                let uv_row = (y / 2) * dw;
                for x in (0..dw).step_by(2) {
                    let sx0 = (x * sw) / dw;
                    let sx1 = ((x + 1) * sw) / dw;
                    let p00 = &row0[sx0 * 4..sx0 * 4 + 4];
                    let p01 = &row0[sx1 * 4..sx1 * 4 + 4];
                    let p10 = &row1[sx0 * 4..sx0 * 4 + 4];
                    let p11 = &row1[sx1 * 4..sx1 * 4 + 4];
                    let b = (i32::from(p00[0]) + i32::from(p01[0]) + i32::from(p10[0]) + i32::from(p11[0])) / 4;
                    let g = (i32::from(p00[1]) + i32::from(p01[1]) + i32::from(p10[1]) + i32::from(p11[1])) / 4;
                    let r = (i32::from(p00[2]) + i32::from(p01[2]) + i32::from(p10[2]) + i32::from(p11[2])) / 4;
                    // BT.709 VideoRange Cb/Cr
                    let cb = 128 + ((-26 * r - 86 * g + 112 * b + 128) >> 8);
                    let cr = 128 + ((112 * r - 102 * g - 10 * b + 128) >> 8);
                    uv_plane[uv_row + x] = cb.clamp(16, 240) as u8;
                    uv_plane[uv_row + x + 1] = cr.clamp(16, 240) as u8;
                }
            }
        }
        Some(buf)
    }

    /// 图像宽度（像素）。
    pub fn width(&self) -> u32 {
        self.0.width
    }

    /// 图像高度（像素）。
    pub fn height(&self) -> u32 {
        self.0.height
    }

    /// 像素格式 FourCC 标识（`'420v'` = `0x3432_3076`）。
    pub fn pixel_format(&self) -> u32 {
        PIXEL_FORMAT_NV12
    }

    /// 写入与 macOS 原生实现一致的确定性滑动亮条测试图样。
    pub fn fill_test_pattern(&self, frame_index: u64) {
        let w = self.0.width as usize;
        let h = self.0.height as usize;
        if w == 0 || h == 0 {
            return;
        }
        let mut guard = self.0.data.lock().unwrap_or_else(|e| e.into_inner());
        let y_len = w * h;
        let (y_plane, uv_plane) = guard.split_at_mut(y_len);
        let bar_x = ((frame_index.wrapping_mul(17)) % (w as u64)) as usize;
        let bar_w = (w / 12).max(8);

        for y in 0..h {
            let row = &mut y_plane[y * w..(y + 1) * w];
            for (x, dst) in row.iter_mut().enumerate() {
                let dx = if x >= bar_x { x - bar_x } else { w - (bar_x - x) };
                if dx < bar_w {
                    *dst = 228;
                } else {
                    *dst = (24 + ((x + y + ((frame_index as usize) * 3)) % 96)) as u8;
                }
            }
        }
        for y in 0..(h / 2) {
            let row = &mut uv_plane[y * w..(y + 1) * w];
            for x in (0..w).step_by(2) {
                row[x] = (96 + ((x + (frame_index as usize)) % 64)) as u8;
                row[x + 1] = (112 + ((y + (frame_index as usize)) % 64)) as u8;
            }
        }
    }

    /// 每隔 4 像素采样计算 Y 平面平均亮度。
    pub fn luma_mean(&self) -> f64 {
        let w = self.0.width as usize;
        let h = self.0.height as usize;
        let guard = self.0.data.lock().unwrap_or_else(|e| e.into_inner());
        let y_plane = &guard[..w * h];
        let mut sum: u64 = 0;
        let mut count: u64 = 0;
        for y in (0..h).step_by(4) {
            let row = &y_plane[y * w..(y + 1) * w];
            for x in (0..w).step_by(4) {
                sum += u64::from(row[x]);
                count += 1;
            }
        }
        if count == 0 {
            0.0
        } else {
            (sum as f64) / (count as f64)
        }
    }

    /// 只读借用连续 Y 平面与交错 UV 平面字节切片。
    pub fn with_planes<R>(&self, f: impl FnOnce(&[u8], &[u8]) -> R) -> R {
        let w = self.0.width as usize;
        let h = self.0.height as usize;
        let guard = self.0.data.lock().unwrap_or_else(|e| e.into_inner());
        let (y, uv) = guard.split_at(w * h);
        f(y, uv)
    }

    /// 拷贝紧凑 NV12 全部字节到目标切片并返回写入长度。
    pub fn copy_nv12_contiguous(&self, dst: &mut [u8]) -> Option<usize> {
        let guard = self.0.data.lock().unwrap_or_else(|e| e.into_inner());
        if dst.len() < guard.len() {
            return None;
        }
        dst[..guard.len()].copy_from_slice(&guard);
        Some(guard.len())
    }

    /// 按 BT.709 VideoRange 将当前 NV12 帧缩放并转换为紧凑 RGB24 字节流。
    pub fn to_rgb24_scaled(&self, dst_width: u16, dst_height: u16) -> Option<Vec<u8>> {
        if dst_width == 0 || dst_height == 0 {
            return None;
        }
        let sw = self.0.width as usize;
        let sh = self.0.height as usize;
        let dw = usize::from(dst_width);
        let dh = usize::from(dst_height);
        let guard = self.0.data.lock().unwrap_or_else(|e| e.into_inner());
        let (y_plane, uv_plane) = guard.split_at(sw * sh);
        let mut out = vec![0u8; dw * dh * 3];
        for dy in 0..dh {
            let sy = (dy * sh) / dh;
            let uv_row = (sy / 2) * sw;
            for dx in 0..dw {
                let sx = (dx * sw) / dw;
                let y_val = i32::from(y_plane[sy * sw + sx]) - 16;
                let uv_idx = uv_row + (sx & !1);
                let cb = i32::from(uv_plane[uv_idx]) - 128;
                let cr = i32::from(uv_plane[uv_idx + 1]) - 128;
                let c = 298 * y_val.max(0);
                let r = ((c + 459 * cr + 128) >> 8).clamp(0, 255) as u8;
                let g = ((c - 55 * cb - 136 * cr + 128) >> 8).clamp(0, 255) as u8;
                let b = ((c + 541 * cb + 128) >> 8).clamp(0, 255) as u8;
                let dst = (dy * dw + dx) * 3;
                out[dst] = r;
                out[dst + 1] = g;
                out[dst + 2] = b;
            }
        }
        Some(out)
    }

    fn is_unique(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }
}

impl fmt::Debug for Nv12Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Nv12Buffer({}x{})", self.width(), self.height())
    }
}

/// 复用固定规格的 NV12 像素缓冲池（Windows 后端与跨平台测试使用）。
pub struct Nv12BufferPool {
    width: u32,
    height: u32,
    buffers: Mutex<VecDeque<Nv12Buffer>>,
}

impl Nv12BufferPool {
    /// 创建固定宽高（偶数且非零）的 NV12 缓冲池。
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return None;
        }
        Some(Self {
            width,
            height,
            buffers: Mutex::new(VecDeque::with_capacity(6)),
        })
    }

    /// 从缓冲池获取可独享写入的 NV12 像素缓冲。
    pub fn get(&self) -> Option<Nv12Buffer> {
        let mut pool = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = pool.iter().position(Nv12Buffer::is_unique) {
            let item = pool.remove(pos)?;
            let cloned = item.clone();
            pool.push_back(item);
            return Some(cloned);
        }
        let fresh = Nv12Buffer::new_nv12(self.width, self.height)?;
        if pool.len() < 8 {
            pool.push_back(fresh.clone());
        }
        Some(fresh)
    }
}

impl fmt::Debug for Nv12BufferPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nv12BufferPool")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_odd_or_zero_dimensions_and_recycles_pool_buffers() {
        assert!(Nv12Buffer::new_nv12(0, 1080).is_none());
        assert!(Nv12Buffer::new_nv12(1920, 0).is_none());
        assert!(Nv12Buffer::new_nv12(1921, 1080).is_none());
        assert!(Nv12Buffer::new_nv12(1920, 1081).is_none());
        assert!(Nv12BufferPool::new(0, 720).is_none());
        assert!(Nv12BufferPool::new(641, 360).is_none());

        let pool = Nv12BufferPool::new(320, 180).expect("pool");
        let a = pool.get().expect("a");
        let b = pool.get().expect("b");
        assert!(!Arc::ptr_eq(&a.0, &b.0));
        drop(a);
        let c = pool.get().expect("c");
        assert!(!Arc::ptr_eq(&b.0, &c.0));
    }

    #[test]
    fn bgra32_scales_to_nv12_and_back_to_rgb24() {
        // 4x4 蓝色/绿色象限测试图
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let idx = (y * 4 + x) * 4;
                if x < 2 {
                    // 纯红 BGRA = (0, 0, 240, 255)
                    bgra[idx] = 0;
                    bgra[idx + 1] = 0;
                    bgra[idx + 2] = 240;
                    bgra[idx + 3] = 255;
                } else {
                    // 纯蓝 BGRA = (240, 0, 0, 255)
                    bgra[idx] = 240;
                    bgra[idx + 1] = 0;
                    bgra[idx + 2] = 0;
                    bgra[idx + 3] = 255;
                }
            }
        }
        let pb = Nv12Buffer::from_bgra32_scaled(4, 4, &bgra, 16, 64, 36).expect("bgra->nv12");
        assert_eq!(pb.pixel_format(), PIXEL_FORMAT_NV12);
        let rgb = pb.to_rgb24_scaled(64, 36).expect("nv12->rgb24");
        // 左半部分应以 R 为主，右半部分应以 B 为主
        let left_px = &rgb[(18 * 64 + 8) * 3..(18 * 64 + 8) * 3 + 3];
        let right_px = &rgb[(18 * 64 + 56) * 3..(18 * 64 + 56) * 3 + 3];
        assert!(left_px[0] > 180 && left_px[2] < 40, "left_px={left_px:?}");
        assert!(right_px[2] > 180 && right_px[0] < 40, "right_px={right_px:?}");
    }

    #[test]
    fn test_pattern_and_plane_copy_work_deterministically() {
        let pb0 = Nv12Buffer::new_nv12(320, 180).expect("pb0");
        let pb1 = Nv12Buffer::new_nv12(320, 180).expect("pb1");
        pb0.fill_test_pattern(0);
        pb1.fill_test_pattern(25);
        assert!((pb0.luma_mean() - pb1.luma_mean()).abs() > 0.2);

        let mut raw = vec![0u8; 320 * 180 * 3 / 2];
        assert_eq!(pb0.copy_nv12_contiguous(&mut raw), Some(raw.len()));
        let rebuilt = Nv12Buffer::from_nv12_planes(320, 180, &raw[..320 * 180], 320, &raw[320 * 180..], 320)
            .expect("rebuild from planes");
        assert!((pb0.luma_mean() - rebuilt.luma_mean()).abs() < 1e-6);
    }
}
