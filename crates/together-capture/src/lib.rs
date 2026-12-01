// SPDX-License-Identifier: GPL-3.0-only
// Design informed by CrossDesk apps/desktop/src/platform/macos/screen_capturer/screen_capturer_sck_impl.mm @ cc2ca42098e8746444861beabdebfde8bba3d542; no code copied.

//! 跨平台低延迟屏幕采集抽象。

use thiserror::Error;

/// 显示器尺寸与主屏信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// 系统显示器标识符（macOS `CGDirectDisplayID`）。
    pub id: u32,
    /// 物理像素宽度。
    pub pixel_width: u32,
    /// 物理像素高度。
    pub pixel_height: u32,
    /// 逻辑点宽度。
    pub point_width: u32,
    /// 逻辑点高度。
    pub point_height: u32,
    /// 是否为主显示器。
    pub is_main: bool,
}

/// 可共享屏幕的顶层应用窗口摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturableWindow {
    /// 平台窗口标识（macOS `CGWindowID` / Windows `HWND`）。
    pub window_id: u32,
    /// 所属应用名称。
    pub app_name: String,
    /// 窗口标题。
    pub title: String,
    /// 窗口内容宽度（逻辑像素/物理像素）。
    pub width: u32,
    /// 窗口内容高度。
    pub height: u32,
    /// 当前是否位于可见桌面。
    pub on_screen: bool,
}

/// 屏幕采集参数配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    /// 目标显示器 ID；`None` 表示主显示器。
    pub display_id: Option<u32>,
    /// 目标单窗口 ID（M6）；非空时覆盖 `display_id` 并采集独立窗口内容。
    pub window_id: Option<u32>,
    /// 输出像素宽度；`None` 表示使用原生像素宽度。
    pub width: Option<u32>,
    /// 输出像素高度；`None` 表示使用原生像素高度。
    pub height: Option<u32>,
    /// 目标采集帧率。
    pub fps: u32,
    /// ScreenCaptureKit 内部缓冲队列深度（裁剪至 3..=8）。
    pub queue_depth: u32,
    /// 是否在画面中绘制鼠标光标。
    pub show_cursor: bool,
    /// 是否排除本进程窗口避免自拍镜像。
    pub exclude_self: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            display_id: None,
            window_id: None,
            width: None,
            height: None,
            fps: 60,
            queue_depth: 3,
            show_cursor: true,
            exclude_self: true,
        }
    }
}

/// 屏幕采集错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CaptureError {
    /// 当前平台尚未实现屏幕采集。
    #[error("screen capture is unsupported on this platform")]
    Unsupported,
    /// 未授予录屏权限。
    #[error("screen recording permission denied")]
    PermissionDenied,
    /// 查询可共享内容或启动采集超时。
    #[error("screen capture operation timed out")]
    Timeout,
    /// 未找到指定显示器。
    #[error("requested display not found")]
    DisplayNotFound,
    /// 未找到指定窗口。
    #[error("requested window not found")]
    WindowNotFound,
    /// 系统采集接口返回错误。
    #[error("platform screen capture error: {0}")]
    Os(String),
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CStr, c_char, c_void};
    use std::fmt;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::NonNull;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use together_media::{PixelBuffer, now_ns};

    use crate::{CapturableWindow, CaptureConfig, CaptureError, DisplayInfo};

    #[repr(C)]
    struct TogetherWindowInfoC {
        window_id: u32,
        width: u32,
        height: u32,
        on_screen: i32,
        app_name: [c_char; 128],
        title: [c_char; 256],
    }

    unsafe extern "C" {
        fn together_cap_preflight() -> i32;
        fn together_cap_request() -> i32;
        fn together_cap_list_displays(ids: *mut u32, max: u32) -> u32;
        fn together_cap_display_info(
            id: u32,
            px_w: *mut u32,
            px_h: *mut u32,
            pt_w: *mut u32,
            pt_h: *mut u32,
            is_main: *mut i32,
        ) -> i32;
        fn together_cap_list_windows(out: *mut TogetherWindowInfoC, max: u32) -> u32;
        fn together_cap_activate_window(window_id: u32) -> i32;
        fn together_cap_start(
            display_id: u32,
            window_id: u32,
            w: u32,
            h: u32,
            fps: u32,
            queue_depth: u32,
            show_cursor: i32,
            exclude_self: i32,
            frame_cb: extern "C" fn(*mut c_void, *mut c_void, u64, u32, u32),
            stopped_cb: extern "C" fn(*mut c_void, i32, *const c_char),
            ctx: *mut c_void,
            out_code: *mut i32,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        fn together_cap_stop(session: *mut c_void);
    }

    /// 采集到的单帧画面。
    #[derive(Debug, Clone)]
    pub struct CapturedFrame {
        /// NV12 像素缓冲。
        pub buffer: PixelBuffer,
        /// 显示帧时间戳（纳秒）。
        pub display_time_ns: u64,
        /// 采集回调接收帧时的本机单调时间（纳秒）。
        pub received_ns: u64,
        /// 自采集会话启动以来的递增帧序号。
        pub sequence: u64,
    }

    struct CallbackState {
        on_frame: Box<dyn FnMut(CapturedFrame) + Send + 'static>,
        sequence: AtomicU64,
    }

    extern "C" fn frame_trampoline(
        ctx: *mut c_void,
        pixel_buffer: *mut c_void,
        display_time_ns: u64,
        _w: u32,
        _h: u32,
    ) {
        if ctx.is_null() || pixel_buffer.is_null() {
            return;
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `ctx` 指向在 `together_cap_stop` 返回后才释放的 `Mutex<CallbackState>`。
            let state_mutex = unsafe { &*(ctx as *const Mutex<CallbackState>) };
            let Ok(mut state) = state_mutex.lock() else {
                return;
            };
            // SAFETY: 原生层传入借用 `CVImageBufferRef`，`from_unretained` 会立即增加引用计数。
            let Some(buffer) = (unsafe { PixelBuffer::from_unretained(pixel_buffer) }) else {
                return;
            };
            let seq = state.sequence.fetch_add(1, Ordering::Relaxed);
            let received_ns = now_ns();
            (state.on_frame)(CapturedFrame {
                buffer,
                display_time_ns,
                received_ns,
                sequence: seq,
            });
        }));
        if let Err(payload) = result {
            tracing::error!("ScreenCaptureKit frame callback panicked: {:?}", payload);
        }
    }

    extern "C" fn stopped_trampoline(_ctx: *mut c_void, code: i32, msg: *const c_char) {
        let message = if msg.is_null() {
            "unknown error".to_string()
        } else {
            // SAFETY: 原生层在回调期传递有效的以 NUL 结尾的 UTF-8 错误串。
            unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned()
        };
        tracing::warn!(code, %message, "ScreenCaptureKit stream stopped asynchronously");
    }

    /// 检查当前进程是否已具备系统录屏权限（不弹窗）。
    pub fn preflight_permission() -> bool {
        // SAFETY: `CGPreflightScreenCaptureAccess` 无内存安全前置要求。
        unsafe { together_cap_preflight() != 0 }
    }

    /// 显式向系统请求录屏权限（仅应由用户触发的 CLI 开关调用）。
    pub fn request_permission() -> bool {
        // SAFETY: `CGRequestScreenCaptureAccess` 无内存安全前置要求。
        unsafe { together_cap_request() != 0 }
    }

    /// 枚举当前活跃显示器及其像素/点分辨率信息。
    pub fn list_displays() -> Result<Vec<DisplayInfo>, CaptureError> {
        // SAFETY: 查询活跃显示器总数。
        let count = unsafe { together_cap_list_displays(std::ptr::null_mut(), 0) };
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut ids = vec![0u32; count as usize];
        // SAFETY: `ids` 容量匹配 `max` 长度。
        let actual = unsafe { together_cap_list_displays(ids.as_mut_ptr(), count) };
        ids.truncate(actual as usize);

        let mut displays = Vec::with_capacity(ids.len());
        for id in ids {
            let (mut px_w, mut px_h, mut pt_w, mut pt_h, mut is_main) = (0u32, 0u32, 0u32, 0u32, 0i32);
            // SAFETY: 各输出指针指向栈上有效变量。
            let st = unsafe { together_cap_display_info(id, &mut px_w, &mut px_h, &mut pt_w, &mut pt_h, &mut is_main) };
            if st == 0 {
                displays.push(DisplayInfo {
                    id,
                    pixel_width: px_w,
                    pixel_height: px_h,
                    point_width: pt_w,
                    point_height: pt_h,
                    is_main: is_main != 0,
                });
            }
        }
        Ok(displays)
    }

    fn c_buf_to_string(buf: &[c_char]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let bytes: Vec<u8> = buf[..len].iter().map(|&c| c as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// 枚举当前桌面顶层可见窗口（调用 `CGWindowListCopyWindowInfo`，不触发 macOS 录屏权限弹窗）。
    pub fn list_windows() -> Result<Vec<CapturableWindow>, CaptureError> {
        let mut raw = Vec::<TogetherWindowInfoC>::with_capacity(64);
        // SAFETY: `TogetherWindowInfoC` 全部字段均允许零初始化。
        raw.resize_with(64, || unsafe { std::mem::zeroed() });
        // SAFETY: `raw` 容量为 64，`together_cap_list_windows` 至多写入 `max` 项。
        let count = unsafe { together_cap_list_windows(raw.as_mut_ptr(), 64) } as usize;
        let out = raw
            .into_iter()
            .take(count.min(64))
            .map(|item| CapturableWindow {
                window_id: item.window_id,
                app_name: c_buf_to_string(&item.app_name),
                title: c_buf_to_string(&item.title),
                width: item.width,
                height: item.height,
                on_screen: item.on_screen != 0,
            })
            .collect();
        Ok(out)
    }

    /// 激活指定本机窗口所属应用并将其前置。
    pub fn activate_window(window_id: u32) -> Result<(), CaptureError> {
        // SAFETY: 按窗口 ID 查询宿主进程 PID 并在主队列激活。
        let rc = unsafe { together_cap_activate_window(window_id) };
        if rc == 0 {
            Ok(())
        } else {
            Err(CaptureError::WindowNotFound)
        }
    }

    /// 运行中的 macOS ScreenCaptureKit 屏幕采集会话。
    pub struct ScreenCapture {
        handle: Option<NonNull<c_void>>,
        cb_ctx: NonNull<Mutex<CallbackState>>,
    }

    // SAFETY: 会话内部使用原生串行派发队列，停止时阻塞排空后释放回调上下文。
    unsafe impl Send for ScreenCapture {}
    // SAFETY: 同上；结构体仅提供 `start` 与消费自身的 `stop`。
    unsafe impl Sync for ScreenCapture {}

    impl ScreenCapture {
        /// 启动 ScreenCaptureKit 采集流并按帧回调。
        pub fn start(
            config: CaptureConfig,
            on_frame: impl FnMut(CapturedFrame) + Send + 'static,
        ) -> Result<Self, CaptureError> {
            let state = Box::new(Mutex::new(CallbackState {
                on_frame: Box::new(on_frame),
                sequence: AtomicU64::new(0),
            }));
            let cb_ptr = Box::into_raw(state);
            let mut out_code = 0i32;
            let mut err_buf = [0 as c_char; 256];

            let (w, h) = match (config.width, config.height) {
                (Some(w), Some(h)) => (w, h),
                _ => (0, 0),
            };

            // SAFETY: 所有指针有效，且 `cb_ptr` 在 `together_cap_stop` 返回后才释放。
            let ptr = unsafe {
                together_cap_start(
                    config.display_id.unwrap_or(0),
                    config.window_id.unwrap_or(0),
                    w,
                    h,
                    config.fps,
                    config.queue_depth,
                    i32::from(config.show_cursor),
                    i32::from(config.exclude_self),
                    frame_trampoline,
                    stopped_trampoline,
                    cb_ptr as *mut c_void,
                    &mut out_code,
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };

            let Some(handle) = NonNull::new(ptr) else {
                // SAFETY: 启动失败，原生层未保留 `cb_ptr`，可直接释放。
                unsafe { drop(Box::from_raw(cb_ptr)) };
                // SAFETY: 原生层已写入以 NUL 结尾的错误消息（或空字符串）。
                let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                return Err(match out_code {
                    1 => CaptureError::PermissionDenied,
                    2 => CaptureError::Timeout,
                    3 => CaptureError::DisplayNotFound,
                    5 => CaptureError::WindowNotFound,
                    _ => CaptureError::Os(msg),
                });
            };

            Ok(Self {
                handle: Some(handle),
                // SAFETY: `Box::into_raw` 永不为空。
                cb_ctx: unsafe { NonNull::new_unchecked(cb_ptr) },
            })
        }

        /// 显式停止采集并排空回调队列。
        pub fn stop(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            if let Some(handle) = self.handle.take() {
                // SAFETY: 先停止并排空串行回调队列，确保之后不再访问 `cb_ctx`。
                unsafe { together_cap_stop(handle.as_ptr()) };
            }
        }
    }

    impl Drop for ScreenCapture {
        fn drop(&mut self) {
            self.stop_inner();
            // SAFETY: `stop_inner` 已保证所有原生回调彻底停止且已释放会话句柄。
            unsafe { drop(Box::from_raw(self.cb_ctx.as_ptr())) };
        }
    }

    impl fmt::Debug for ScreenCapture {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("ScreenCapture")
                .field("active", &self.handle.is_some())
                .finish()
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::{
    CapturedFrame, ScreenCapture, activate_window, list_displays, list_windows, preflight_permission,
    request_permission,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    CapturedFrame, ScreenCapture, activate_window, list_displays, list_windows, preflight_permission,
    request_permission,
};

#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported {
    use crate::{CapturableWindow, CaptureConfig, CaptureError, DisplayInfo};

    /// 非 macOS/Windows 平台上的采集帧占位定义。
    #[derive(Debug, Clone)]
    pub struct CapturedFrame {
        /// 显示时间戳（纳秒）。
        pub display_time_ns: u64,
        /// 接收时间戳（纳秒）。
        pub received_ns: u64,
        /// 递增帧序号。
        pub sequence: u64,
    }

    /// 检查录屏权限（未实现平台返回 false）。
    pub fn preflight_permission() -> bool {
        false
    }

    /// 请求录屏权限（未实现平台返回 false）。
    pub fn request_permission() -> bool {
        false
    }

    /// 枚举显示器（当前平台未实现）。
    pub fn list_displays() -> Result<Vec<DisplayInfo>, CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// 枚举顶层窗口（当前平台未实现）。
    pub fn list_windows() -> Result<Vec<CapturableWindow>, CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// 激活指定窗口（当前平台未实现）。
    pub fn activate_window(_window_id: u32) -> Result<(), CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// 占位采集会话。
    #[derive(Debug)]
    pub struct ScreenCapture;

    impl ScreenCapture {
        /// 启动采集（当前平台未实现，返回 `Unsupported`）。
        pub fn start(
            _config: CaptureConfig,
            _on_frame: impl FnMut(CapturedFrame) + Send + 'static,
        ) -> Result<Self, CaptureError> {
            Err(CaptureError::Unsupported)
        }

        /// 停止采集占位方法。
        pub fn stop(self) {}
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub use unsupported::{
    CapturedFrame, ScreenCapture, activate_window, list_displays, list_windows, preflight_permission,
    request_permission,
};

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn active_displays_and_windows_and_preflight_return_promptly() {
        let displays = list_displays().expect("list displays");
        assert!(!displays.is_empty(), "expected at least one active display");
        for d in &displays {
            assert!(d.pixel_width > 0 && d.pixel_height > 0);
        }
        let windows = list_windows().expect("list windows without tcc popup");
        for w in &windows {
            assert!(w.window_id > 0 && w.width >= 80 && w.height >= 60);
        }
        let _granted = preflight_permission();
    }

    #[test]
    fn start_without_permission_fails_fast_without_prompt() {
        if preflight_permission() {
            return;
        }
        let started = Instant::now();
        let res = ScreenCapture::start(CaptureConfig::default(), |_| {});
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(res, Err(CaptureError::PermissionDenied)));
    }

    #[test]
    #[ignore = "requires Screen Recording permission"]
    fn capture_main_display_live_frames() {
        assert!(preflight_permission(), "Screen Recording permission required");
        let displays = list_displays().expect("list displays");
        let main = displays.iter().find(|d| d.is_main).expect("main display");

        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let expected_w = main.pixel_width;
        let expected_h = main.pixel_height;

        let cap = ScreenCapture::start(
            CaptureConfig {
                fps: 30,
                ..Default::default()
            },
            move |frame| {
                assert_eq!(frame.buffer.pixel_format(), 0x3432_3076);
                assert_eq!(frame.buffer.width(), expected_w);
                assert_eq!(frame.buffer.height(), expected_h);
                count_cb.fetch_add(1, Ordering::Relaxed);
            },
        )
        .expect("start ScreenCapture");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && count.load(Ordering::Relaxed) < 10 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let got = count.load(Ordering::Relaxed);
        cap.stop();
        assert!(got >= 10, "expected >= 10 frames within 3s, got {got}");
    }
}
