// SPDX-License-Identifier: GPL-3.0-only

//! 共享视频帧原语与高精度单调时钟。

pub mod nv12;

/// 返回自进程可比的单调时间（纳秒），macOS 使用 `CLOCK_UPTIME_RAW`。
pub fn now_ns() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `together_now_ns` 是无副作用的纯时钟读取 C 函数。
        unsafe { macos::together_now_ns() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let epoch = EPOCH.get_or_init(Instant::now);
        epoch.elapsed().as_nanos() as u64
    }
}

/// 视频编码格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    /// ITU-T H.264 / AVC（Annex-B 码流）。
    H264,
}

/// 已编码的视频帧（Annex-B 载荷）。
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    /// Annex-B 字节流（关键帧前包含 SPS/PPS）。
    pub data: Vec<u8>,
    /// 是否为 IDR 关键帧。
    pub keyframe: bool,
    /// 显示时间戳（纳秒）。
    pub pts_ns: i64,
    /// 编码器输出时刻的单调时间戳（纳秒）。
    pub encoded_ns: u64,
}

/// 生成确定性的 RGB24 测试缩略图画面（用于无头或无录屏权限的自动化测试与降级预览）。
pub fn synthetic_rgb24_thumbnail(width: u16, height: u16, frame_index: u64) -> Vec<u8> {
    let w = usize::from(width.max(1));
    let h = usize::from(height.max(1));
    let mut rgb = vec![0u8; w * h * 3];
    let bar_x = ((frame_index * 23) as usize) % w;
    let bar_w = (w / 10).max(4);
    for y in 0..h {
        let grad_y = ((y * 64) / h) as u8;
        for x in 0..w {
            let grad_x = ((x * 56) / w) as u8;
            let in_bar = x >= bar_x && x < (bar_x + bar_w).min(w);
            let idx = (y * w + x) * 3;
            if in_bar {
                rgb[idx] = 248;
                rgb[idx + 1] = 108;
                rgb[idx + 2] = 148;
            } else {
                rgb[idx] = 24u8.saturating_add(grad_x);
                rgb[idx + 1] = 28u8.saturating_add(grad_y);
                rgb[idx + 2] = 44u8.saturating_add(grad_y / 2);
            }
        }
    }
    rgb
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::fmt;
    use std::ptr::NonNull;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRetain(cf: *const c_void) -> *const c_void;
        fn CFRelease(cf: *const c_void);
        #[cfg(test)]
        fn CFGetRetainCount(cf: *const c_void) -> isize;
    }

    unsafe extern "C" {
        pub(super) fn together_now_ns() -> u64;
        fn together_pb_create_nv12(w: u32, h: u32) -> *mut c_void;
        fn together_pb_pool_create(w: u32, h: u32) -> *mut c_void;
        fn together_pb_pool_get(pool: *mut c_void) -> *mut c_void;
        fn together_pb_pool_destroy(pool: *mut c_void);
        fn together_pb_fill_pattern(pb: *mut c_void, frame_index: u64);
        fn together_pb_luma_mean(pb: *mut c_void) -> f64;
        fn together_pb_width(pb: *mut c_void) -> u32;
        fn together_pb_height(pb: *mut c_void) -> u32;
        fn together_pb_format(pb: *mut c_void) -> u32;
        fn together_pb_to_rgb24_scaled(pb: *mut c_void, dst_rgb: *mut u8, dst_w: u32, dst_h: u32) -> i32;
    }

    /// 持有 `+1` CoreFoundation 引用的 macOS `CVPixelBufferRef`。
    pub struct PixelBuffer(NonNull<c_void>);

    // SAFETY: CoreVideo 的 `CVPixelBufferRef` 引用计数原子递增递减，跨线程传递所有权或
    // 只读属性查询由 CoreFoundation 与锁地址机制保证线程安全。
    unsafe impl Send for PixelBuffer {}
    // SAFETY: 同上；写入像素需显式持有唯一访问或在填充阶段完成，其引用本身支持并发读取只读元信息。
    unsafe impl Sync for PixelBuffer {}

    impl PixelBuffer {
        /// 从已持有 `+1` 引用的裸指针构造，接管其所有权。
        ///
        /// # Safety
        /// `ptr` 必须为空指针，或者是指向有效 `CVPixelBufferRef` 且调用方转让给本实例一个 `+1` 引用计数。
        pub unsafe fn from_retained(ptr: *mut c_void) -> Option<Self> {
            NonNull::new(ptr).map(Self)
        }

        /// 从非持有借用指针构造，会立即调用 `CFRetain`。
        ///
        /// # Safety
        /// `ptr` 必须为空指针，或在调用期间指向有效的 `CVPixelBufferRef`。
        pub unsafe fn from_unretained(ptr: *mut c_void) -> Option<Self> {
            let nn = NonNull::new(ptr)?;
            // SAFETY: 调用方保证 `nn` 为有效 CF 对象指针，CFRetain 增加其引用计数并返回同一地址。
            let retained = unsafe { CFRetain(nn.as_ptr()) } as *mut c_void;
            NonNull::new(retained).map(Self)
        }

        /// 分配指定偶尺寸的 NV12（`'420v'`）IOSurface + Metal 兼容像素缓冲。
        pub fn new_nv12(width: u32, height: u32) -> Option<Self> {
            // SAFETY: `together_pb_create_nv12` 返回 `+1` 持有的 `CVPixelBufferRef` 或空指针。
            let ptr = unsafe { together_pb_create_nv12(width, height) };
            // SAFETY: 若非空，已获得原生层返回的唯一 `+1` 引用。
            unsafe { Self::from_retained(ptr) }
        }

        /// 返回底层 `CVPixelBufferRef` 裸指针（不转移所有权）。
        pub fn as_ptr(&self) -> *mut c_void {
            self.0.as_ptr()
        }

        /// 图像宽度（像素）。
        pub fn width(&self) -> u32 {
            // SAFETY: `self.0` 保证在生命周期内指向有效 `CVPixelBufferRef`。
            unsafe { together_pb_width(self.0.as_ptr()) }
        }

        /// 图像高度（像素）。
        pub fn height(&self) -> u32 {
            // SAFETY: `self.0` 保证在生命周期内指向有效 `CVPixelBufferRef`。
            unsafe { together_pb_height(self.0.as_ptr()) }
        }

        /// CoreVideo 像素格式 FourCC（如 `'420v'` = `0x34323076`）。
        pub fn pixel_format(&self) -> u32 {
            // SAFETY: `self.0` 保证在生命周期内指向有效 `CVPixelBufferRef`。
            unsafe { together_pb_format(self.0.as_ptr()) }
        }

        /// 向 NV12 缓冲写入随 `frame_index` 平移的确定性亮条测试图样。
        pub fn fill_test_pattern(&self, frame_index: u64) {
            // SAFETY: `self.0` 为有效 `CVPixelBufferRef`，内部加锁写入后解锁。
            unsafe { together_pb_fill_pattern(self.0.as_ptr(), frame_index) }
        }

        /// 对 Y 平面每 4 个像素采样计算平均亮度。
        pub fn luma_mean(&self) -> f64 {
            // SAFETY: `self.0` 为有效 `CVPixelBufferRef`，内部只读加锁采样后解锁。
            unsafe { together_pb_luma_mean(self.0.as_ptr()) }
        }

        /// 将当前 NV12 像素缓冲缩放并转换为紧凑 RGB24 字节流（BT.709）。
        pub fn to_rgb24_scaled(&self, dst_width: u16, dst_height: u16) -> Option<Vec<u8>> {
            if dst_width == 0 || dst_height == 0 {
                return None;
            }
            let len = usize::from(dst_width) * usize::from(dst_height) * 3;
            let mut rgb = vec![0u8; len];
            // SAFETY: `self.0` 为有效 `CVPixelBufferRef`，`rgb` 可写且长度与尺寸精确匹配。
            let rc = unsafe {
                together_pb_to_rgb24_scaled(
                    self.0.as_ptr(),
                    rgb.as_mut_ptr(),
                    u32::from(dst_width),
                    u32::from(dst_height),
                )
            };
            (rc == 0).then_some(rgb)
        }
    }

    impl Clone for PixelBuffer {
        fn clone(&self) -> Self {
            // SAFETY: `self.0` 指向有效 CF 对象，CFRetain 返回同一对象的 `+1` 引用。
            let retained = unsafe { CFRetain(self.0.as_ptr()) } as *mut c_void;
            Self(NonNull::new(retained).expect("CFRetain returned null"))
        }
    }

    impl Drop for PixelBuffer {
        fn drop(&mut self) {
            // SAFETY: `self` 持有一个平衡的 CF 引用，Drop 时释放一次。
            unsafe { CFRelease(self.0.as_ptr()) }
        }
    }

    impl fmt::Debug for PixelBuffer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "PixelBuffer({}x{})", self.width(), self.height())
        }
    }

    /// 复用固定规格的 macOS `CVPixelBufferPoolRef`。
    pub struct PixelBufferPool(NonNull<c_void>);

    // SAFETY: `CVPixelBufferPoolRef` 与 `CVPixelBufferPoolCreatePixelBuffer` 内部维护线程安全池。
    unsafe impl Send for PixelBufferPool {}
    // SAFETY: 同上。
    unsafe impl Sync for PixelBufferPool {}

    impl PixelBufferPool {
        /// 创建固定宽高（偶数且非零）的 NV12 像素缓冲池。
        pub fn new(width: u32, height: u32) -> Option<Self> {
            // SAFETY: `together_pb_pool_create` 返回 `+1` 持有的缓冲池或空指针。
            let ptr = unsafe { together_pb_pool_create(width, height) };
            NonNull::new(ptr).map(Self)
        }

        /// 从缓冲池申请一个 NV12 `PixelBuffer`。
        pub fn get(&self) -> Option<PixelBuffer> {
            // SAFETY: `self.0` 为有效池对象，返回 `+1` 持有的 `CVPixelBufferRef` 或空指针。
            let ptr = unsafe { together_pb_pool_get(self.0.as_ptr()) };
            // SAFETY: 若非空，由原生层刚从缓冲池分配并交付 `+1` 引用。
            unsafe { PixelBuffer::from_retained(ptr) }
        }
    }

    impl Drop for PixelBufferPool {
        fn drop(&mut self) {
            // SAFETY: `self.0` 为构造时持有的有效 `CVPixelBufferPoolRef`。
            unsafe { together_pb_pool_destroy(self.0.as_ptr()) }
        }
    }

    impl fmt::Debug for PixelBufferPool {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_tuple("PixelBufferPool").field(&self.0).finish()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::now_ns;

        #[test]
        fn nv12_allocation_and_odd_zero_rejection() {
            assert!(PixelBuffer::new_nv12(0, 1080).is_none());
            assert!(PixelBuffer::new_nv12(1920, 0).is_none());
            assert!(PixelBuffer::new_nv12(1921, 1080).is_none());
            assert!(PixelBuffer::new_nv12(1920, 1081).is_none());
            assert!(PixelBufferPool::new(0, 0).is_none());
            assert!(PixelBufferPool::new(1921, 1080).is_none());

            let pb = PixelBuffer::new_nv12(1920, 1080).expect("allocate 1080p NV12");
            assert_eq!(pb.width(), 1920);
            assert_eq!(pb.height(), 1080);
            assert_eq!(pb.pixel_format(), 0x3432_3076); // '420v'
        }

        #[test]
        fn clone_and_drop_balance_cf_retain_count() {
            let pb = PixelBuffer::new_nv12(640, 360).expect("allocate NV12");
            // SAFETY: `pb` 持有有效 CF 对象。
            let before = unsafe { CFGetRetainCount(pb.as_ptr()) };
            let cloned = pb.clone();
            // SAFETY: 同上。
            let during = unsafe { CFGetRetainCount(pb.as_ptr()) };
            assert_eq!(during, before + 1);
            drop(cloned);
            // SAFETY: `pb` 仍活着，引用计数应回落至克隆前数值。
            let after = unsafe { CFGetRetainCount(pb.as_ptr()) };
            assert_eq!(after, before);
        }

        #[test]
        fn pool_yields_distinct_live_buffers() {
            let pool = PixelBufferPool::new(640, 360).expect("create pool");
            let a = pool.get().expect("get first");
            let b = pool.get().expect("get second");
            assert_ne!(a.as_ptr(), b.as_ptr());
            assert_eq!(a.width(), 640);
            assert_eq!(b.height(), 360);
        }

        #[test]
        fn test_pattern_is_deterministic_and_varies_with_index() {
            let pb_a = PixelBuffer::new_nv12(1920, 1080).expect("pb a");
            let pb_b = PixelBuffer::new_nv12(1920, 1080).expect("pb b");
            pb_a.fill_test_pattern(0);
            pb_b.fill_test_pattern(0);
            let mean_0a = pb_a.luma_mean();
            let mean_0b = pb_b.luma_mean();
            assert!((mean_0a - mean_0b).abs() < 1e-6);

            pb_b.fill_test_pattern(30);
            let mean_30 = pb_b.luma_mean();
            assert!(
                (mean_0a - mean_30).abs() > 0.5,
                "expected distinct luma mean: {mean_0a} vs {mean_30}"
            );
        }

        #[test]
        fn monotonic_clock_is_non_decreasing() {
            let t0 = now_ns();
            std::thread::sleep(std::time::Duration::from_millis(2));
            let t1 = now_ns();
            assert!(t1 >= t0);
            assert!(t1 - t0 >= 1_000_000);
        }

        #[test]
        fn nv12_pixel_buffer_scales_to_rgb24_and_synthetic_thumbnail_varies() {
            let pb = PixelBuffer::new_nv12(640, 360).expect("allocate NV12");
            pb.fill_test_pattern(2);
            let rgb = pb.to_rgb24_scaled(160, 90).expect("scale to RGB24");
            assert_eq!(rgb.len(), 160 * 90 * 3);
            assert!(rgb.iter().any(|&v| v > 150));

            let s0 = crate::synthetic_rgb24_thumbnail(160, 90, 0);
            let s1 = crate::synthetic_rgb24_thumbnail(160, 90, 3);
            assert_eq!(s0.len(), 160 * 90 * 3);
            assert_ne!(s0, s1);
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::{PixelBuffer, PixelBufferPool};

#[cfg(windows)]
pub use nv12::{Nv12Buffer as PixelBuffer, Nv12BufferPool as PixelBufferPool};
