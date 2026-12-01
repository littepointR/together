// SPDX-License-Identifier: GPL-3.0-only

//! 跨平台低延迟原生视频渲染窗口。

use thiserror::Error;

/// 视频渲染错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RenderError {
    /// 当前平台尚未实现原生视频渲染。
    #[error("native video rendering is unsupported on this platform")]
    Unsupported,
    /// 原生窗口创建失败。
    #[error("failed to create native video window")]
    CreateFailed,
}

/// 原生渲染窗口内容区在桌面坐标系（左上角原点、y 向下）中的几何位置与焦点状态。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub active: bool,
    pub fullscreen: bool,
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CString, c_char, c_void};
    use std::fmt;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::NonNull;
    use std::sync::Mutex;

    use together_media::PixelBuffer;

    use crate::{RenderError, WindowGeometry};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FfiWindowGeometry {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        active: bool,
        fullscreen: bool,
    }

    impl From<FfiWindowGeometry> for WindowGeometry {
        fn from(value: FfiWindowGeometry) -> Self {
            Self {
                x: value.x,
                y: value.y,
                width: value.width,
                height: value.height,
                active: value.active,
                fullscreen: value.fullscreen,
            }
        }
    }

    unsafe extern "C" {
        fn together_render_app_init();
        fn together_render_app_run();
        fn together_render_app_stop();
        fn together_render_window_create(
            title: *const c_char,
            w_pt: u32,
            h_pt: u32,
            on_close: extern "C" fn(*mut c_void),
            on_geom: extern "C" fn(*mut c_void, FfiWindowGeometry),
            ctx: *mut c_void,
        ) -> *mut c_void;
        fn together_render_enqueue(win: *mut c_void, pixel_buffer: *mut c_void, pts_ns: i64);
        fn together_render_frames_enqueued(win: *mut c_void) -> u64;
        fn together_render_window_focus(win: *mut c_void);
        fn together_render_window_set_content_size(win: *mut c_void, w_pt: u32, h_pt: u32);
        fn together_render_window_set_fullscreen(win: *mut c_void, fullscreen: bool);
        fn together_render_window_geometry(win: *mut c_void, out_geom: *mut FfiWindowGeometry) -> bool;
        fn together_render_window_destroy(win: *mut c_void);
    }

    type CloseCallback = Box<dyn FnMut() + Send + 'static>;
    type GeometryCallback = Box<dyn FnMut(WindowGeometry) + Send + 'static>;

    struct Callbacks {
        on_close: CloseCallback,
        on_geom: GeometryCallback,
    }

    extern "C" fn close_trampoline(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `ctx` 指向在 `together_render_window_destroy` 返回后才释放的 `Mutex<Callbacks>`。
            let cb_mutex = unsafe { &*(ctx as *const Mutex<Callbacks>) };
            if let Ok(mut cb) = cb_mutex.lock() {
                (cb.on_close)();
            }
        }));
        if let Err(payload) = result {
            tracing::error!("VideoWindow close callback panicked: {:?}", payload);
        }
    }

    extern "C" fn geom_trampoline(ctx: *mut c_void, geom: FfiWindowGeometry) {
        if ctx.is_null() {
            return;
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `ctx` 指向在 `together_render_window_destroy` 返回后才释放的 `Mutex<Callbacks>`。
            let cb_mutex = unsafe { &*(ctx as *const Mutex<Callbacks>) };
            if let Ok(mut cb) = cb_mutex.lock() {
                (cb.on_geom)(geom.into());
            }
        }));
        if let Err(payload) = result {
            tracing::error!("VideoWindow geometry callback panicked: {:?}", payload);
        }
    }

    /// 独立原生工具进程的应用事件循环辅助函数。
    ///
    /// 注意：`init` 与 `run` 必须在主线程调用（用于独立 CLI/测试工具；
    /// 集成进 Tauri 时将直接使用窗口而不接管主事件循环）。
    pub mod app {
        use super::{together_render_app_init, together_render_app_run, together_render_app_stop};

        /// 初始化 `NSApplication`（仅限主线程调用）。
        pub fn init() {
            // SAFETY: 调用方确保在进程主线程调用。
            unsafe { together_render_app_init() }
        }

        /// 进入 AppKit 主事件循环直到调用 `stop`（仅限主线程调用）。
        pub fn run() {
            // SAFETY: 调用方确保在进程主线程调用。
            unsafe { together_render_app_run() }
        }

        /// 从任意线程唤醒并退出 `run()` 主事件循环。
        pub fn stop() {
            // SAFETY: 原生实现通过 `dispatch_async(main_queue)` 安全派发退出事件。
            unsafe { together_render_app_stop() }
        }
    }

    /// 挂载 `AVSampleBufferDisplayLayer` 的原生 macOS 视频窗口。
    pub struct VideoWindow {
        handle: NonNull<c_void>,
        cb_ctx: NonNull<Mutex<Callbacks>>,
    }

    // SAFETY: 原生创建/销毁自动派发至主队列，帧提交通过内部串行队列同步。
    unsafe impl Send for VideoWindow {}
    // SAFETY: 同上；`enqueue` 使用原生内部串行队列。
    unsafe impl Sync for VideoWindow {}

    impl VideoWindow {
        /// 创建原生长宽为逻辑点 `width_pt x height_pt` 的视频窗口。
        pub fn new(
            title: &str,
            width_pt: u32,
            height_pt: u32,
            on_close: impl FnMut() + Send + 'static,
        ) -> Result<Self, RenderError> {
            Self::new_with_callbacks(title, width_pt, height_pt, on_close, |_| {})
        }

        /// 创建原生视频窗口并监听关闭与内容区几何/焦点/全屏变化。
        pub fn new_with_callbacks(
            title: &str,
            width_pt: u32,
            height_pt: u32,
            on_close: impl FnMut() + Send + 'static,
            on_geometry: impl FnMut(WindowGeometry) + Send + 'static,
        ) -> Result<Self, RenderError> {
            let c_title = CString::new(title).unwrap_or_else(|_| CString::new("Together").unwrap());
            let callbacks = Callbacks {
                on_close: Box::new(on_close),
                on_geom: Box::new(on_geometry),
            };
            let cb_ptr = Box::into_raw(Box::new(Mutex::new(callbacks)));
            // SAFETY: 标题指针与回调上下文有效，销毁后才释放 `cb_ptr`。
            let ptr = unsafe {
                together_render_window_create(
                    c_title.as_ptr(),
                    width_pt,
                    height_pt,
                    close_trampoline,
                    geom_trampoline,
                    cb_ptr as *mut c_void,
                )
            };
            let Some(handle) = NonNull::new(ptr) else {
                // SAFETY: 创建失败未保留 `cb_ptr`，可直接回收。
                unsafe { drop(Box::from_raw(cb_ptr)) };
                return Err(RenderError::CreateFailed);
            };
            Ok(Self {
                handle,
                // SAFETY: `Box::into_raw` 永不为空。
                cb_ctx: unsafe { NonNull::new_unchecked(cb_ptr) },
            })
        }

        /// 将一帧解码后的 NV12 像素缓冲提交到 `AVSampleBufferDisplayLayer` 立即渲染。
        pub fn enqueue(&self, buffer: &PixelBuffer, pts_ns: i64) {
            // SAFETY: `self.handle` 与 `buffer.as_ptr()` 有效；原生层同步提交进渲染队列。
            unsafe { together_render_enqueue(self.handle.as_ptr(), buffer.as_ptr(), pts_ns) }
        }

        /// 已成功入队的渲染帧数。
        pub fn frames_enqueued(&self) -> u64 {
            // SAFETY: `self.handle` 在生命周期内有效。
            unsafe { together_render_frames_enqueued(self.handle.as_ptr()) }
        }

        /// 将渲染窗口前置并激活。
        pub fn focus(&self) {
            // SAFETY: `self.handle` 在生命周期内有效；原生层通过主队列安全操作 `NSWindow`。
            unsafe { together_render_window_focus(self.handle.as_ptr()) }
        }

        /// 调整渲染窗口内容区逻辑点尺寸并锁定宽高比。
        pub fn set_content_size(&self, width_pt: u32, height_pt: u32) {
            // SAFETY: `self.handle` 在生命周期内有效；原生层通过主队列安全调整尺寸。
            unsafe { together_render_window_set_content_size(self.handle.as_ptr(), width_pt, height_pt) }
        }

        /// 进入或退出原生 macOS 全屏 Space。
        pub fn set_fullscreen(&self, fullscreen: bool) {
            // SAFETY: `self.handle` 在生命周期内有效；原生层通过主队列安全切换全屏状态。
            unsafe { together_render_window_set_fullscreen(self.handle.as_ptr(), fullscreen) }
        }

        /// 读取缓存的窗口内容区 Quartz 几何信息与焦点/全屏状态。
        pub fn geometry(&self) -> Option<WindowGeometry> {
            let mut raw = FfiWindowGeometry {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
                active: false,
                fullscreen: false,
            };
            // SAFETY: `self.handle` 在生命周期内有效；`out_geom` 指向有效栈变量。
            let ok = unsafe { together_render_window_geometry(self.handle.as_ptr(), &mut raw) };
            ok.then(|| raw.into())
        }
    }

    impl Drop for VideoWindow {
        fn drop(&mut self) {
            // SAFETY: 先清空代理并在主线程关闭窗口、排空渲染队列，确保无回调后再释放 `cb_ctx`。
            unsafe {
                together_render_window_destroy(self.handle.as_ptr());
                drop(Box::from_raw(self.cb_ctx.as_ptr()));
            }
        }
    }

    impl fmt::Debug for VideoWindow {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("VideoWindow")
                .field("frames_enqueued", &self.frames_enqueued())
                .field("geometry", &self.geometry())
                .finish()
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::{VideoWindow, app};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{VideoWindow, app};

#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported {
    use crate::{RenderError, WindowGeometry};

    /// 非 macOS 平台上的事件循环占位模块。
    pub mod app {
        /// 初始化事件循环占位方法。
        pub fn init() {}
        /// 运行事件循环占位方法。
        pub fn run() {}
        /// 停止事件循环占位方法。
        pub fn stop() {}
    }

    /// 非 macOS 平台上的渲染窗口占位定义。
    #[derive(Debug)]
    pub struct VideoWindow;

    impl VideoWindow {
        /// 当前平台未实现，固定返回 `Unsupported`。
        pub fn new(
            _title: &str,
            _width_pt: u32,
            _height_pt: u32,
            _on_close: impl FnMut() + Send + 'static,
        ) -> Result<Self, RenderError> {
            Err(RenderError::Unsupported)
        }

        /// 当前平台未实现，固定返回 `Unsupported`。
        pub fn new_with_callbacks(
            _title: &str,
            _width_pt: u32,
            _height_pt: u32,
            _on_close: impl FnMut() + Send + 'static,
            _on_geometry: impl FnMut(WindowGeometry) + Send + 'static,
        ) -> Result<Self, RenderError> {
            Err(RenderError::Unsupported)
        }

        /// 已入队帧数占位实现。
        pub fn frames_enqueued(&self) -> u64 {
            0
        }

        /// 前置窗口占位实现。
        pub fn focus(&self) {}

        /// 调整窗口尺寸占位实现。
        pub fn set_content_size(&self, _width_pt: u32, _height_pt: u32) {}

        /// 全屏切换占位实现。
        pub fn set_fullscreen(&self, _fullscreen: bool) {}

        /// 窗口几何查询占位实现。
        pub fn geometry(&self) -> Option<WindowGeometry> {
            None
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub use unsupported::{VideoWindow, app};
