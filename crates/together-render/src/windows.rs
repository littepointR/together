// SPDX-License-Identifier: GPL-3.0-only

//! Windows Win32 + D3D11 Flip-Model 原生视频渲染窗口（GPU NV12 VideoProcessor，无可用视频设备时回退 CPU BGRA 上传）。

use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use together_media::PixelBuffer;
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_WRITE,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateSolidBrush, DeleteObject, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowPlacement, HWND_TOP, IsIconic, MSG, PM_REMOVE, PeekMessageW,
    PostMessageW, RegisterClassExW, SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPLACEMENT, WM_ACTIVATE, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_MOVE, WM_QUIT, WM_SIZE, WNDCLASSEXW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
    WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, HSTRING, Interface, w};

use crate::{RenderError, WindowGeometry};

const WM_TOGETHER_WAKE: u32 = WM_APP + 1;

static APP_STOP: AtomicBool = AtomicBool::new(false);

/// 独立原生工具进程的 Windows 事件循环辅助模块。
pub mod app {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WM_QUIT,
    };

    use super::APP_STOP;

    /// 初始化当前线程的 Per-Monitor-V2 DPI 感知上下文。
    pub fn init() {
        // SAFETY: 在调用方线程设置 Per-Monitor V2 DPI 感知。
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        APP_STOP.store(false, Ordering::Release);
    }

    /// 阻塞泵取并分发本线程 Win32 消息直到调用 `stop()` 或收到 `WM_QUIT`。
    pub fn run() {
        let mut msg = MSG::default();
        while !APP_STOP.load(Ordering::Acquire) {
            // SAFETY: 处理调用线程所属窗口队列的消息。
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return;
                }
                // SAFETY: 标准 Win32 消息分发。
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    /// 通知 `run()` 事件循环退出。
    pub fn stop() {
        APP_STOP.store(true, Ordering::Release);
    }
}

enum RenderCommand {
    Frame(PixelBuffer),
    Focus,
    SetContentSize { width_pt: u32, height_pt: u32 },
    SetFullscreen(bool),
    Shutdown,
}

struct WindowShared {
    latest_geom: Mutex<Option<WindowGeometry>>,
    frames_enqueued: AtomicU64,
    hwnd_raw: Mutex<Option<isize>>,
    on_close: Mutex<Box<dyn FnMut() + Send + 'static>>,
    on_geom: Mutex<Box<dyn FnMut(WindowGeometry) + Send + 'static>>,
}

struct WindowUserData {
    shared: Arc<WindowShared>,
    fullscreen: bool,
    saved_style: WINDOW_STYLE,
    saved_placement: WINDOWPLACEMENT,
}

impl WindowUserData {
    fn current_geometry(&self, hwnd: HWND) -> Option<WindowGeometry> {
        let mut rc = RECT::default();
        // SAFETY: `hwnd` 为存活窗口句柄。
        unsafe { GetClientRect(hwnd, &mut rc) }.ok()?;
        let mut tl = POINT { x: rc.left, y: rc.top };
        // SAFETY: 将客户区左上角转换为虚拟桌面屏幕坐标。
        if !unsafe { ClientToScreen(hwnd, &mut tl) }.as_bool() {
            return None;
        }
        // SAFETY: 查询前台窗口及最小化状态以判定激活与否。
        let active = unsafe { GetForegroundWindow() == hwnd && !IsIconic(hwnd).as_bool() };
        Some(WindowGeometry {
            x: f64::from(tl.x),
            y: f64::from(tl.y),
            width: f64::from((rc.right - rc.left).max(0)),
            height: f64::from((rc.bottom - rc.top).max(0)),
            active,
            fullscreen: self.fullscreen,
        })
    }

    fn publish_geometry(&self, hwnd: HWND) {
        let Some(geom) = self.current_geometry(hwnd) else {
            return;
        };
        if let Ok(mut guard) = self.shared.latest_geom.lock() {
            *guard = Some(geom);
        }
        if let Ok(mut cb) = self.shared.on_geom.lock() {
            cb(geom);
        }
    }
}

struct D3dPresenter {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    backbuffer_w: u32,
    backbuffer_h: u32,
    video_device: Option<ID3D11VideoDevice>,
    video_ctx: Option<ID3D11VideoContext>,
    vp_enum: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    vp_in_tex: Option<(u32, u32, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    fallback_bgra: Option<(u32, u32, ID3D11Texture2D)>,
}

impl D3dPresenter {
    fn new(hwnd: HWND, init_w: u32, init_h: u32) -> Result<Self, RenderError> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut chosen = None;
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut dev = None;
            let mut ctx = None;
            // SAFETY: 创建支持 BGRA/D2D/VideoProcessor 的 D3D11 设备。
            let res = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
            };
            if res.is_ok()
                && let (Some(d), Some(c)) = (dev, ctx)
            {
                chosen = Some((d, c));
                break;
            }
        }
        let (device, ctx) = chosen.ok_or(RenderError::CreateFailed)?;
        let dxgi_dev: IDXGIDevice = device.cast().map_err(|_| RenderError::CreateFailed)?;
        // SAFETY: 从 `IDXGIDevice` 逐级获取创建 `IDXGISwapChain1` 的 `IDXGIFactory2`。
        let adapter = unsafe { dxgi_dev.GetAdapter() }.map_err(|_| RenderError::CreateFailed)?;
        // SAFETY: 父对象即 `IDXGIFactory2`。
        let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }.map_err(|_| RenderError::CreateFailed)?;

        let bw = init_w.max(160);
        let bh = init_h.max(120);
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: bw,
            Height: bh,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        // SAFETY: 在所属 HWND 上创建 Flip-Discard 交换链并关闭 DXGI 自动 Alt+Enter 切换（由我们掌控全屏状态）。
        let swap_chain = unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &sc_desc, None, None) }
            .map_err(|_| RenderError::CreateFailed)?;
        // SAFETY: `hwnd` 属于本窗口且与当前交换链绑定。
        let _ = unsafe { factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) };

        let video_device: Option<ID3D11VideoDevice> = device.cast().ok();
        let video_ctx: Option<ID3D11VideoContext> = ctx.cast().ok();

        Ok(Self {
            device,
            ctx,
            swap_chain,
            backbuffer_w: bw,
            backbuffer_h: bh,
            video_device,
            video_ctx,
            vp_enum: None,
            vp: None,
            vp_in_tex: None,
            fallback_bgra: None,
        })
    }

    fn resize_if_needed(&mut self, hwnd: HWND) {
        let mut rc = RECT::default();
        // SAFETY: 查询窗口客户区物理像素尺寸。
        if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
            return;
        }
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        if w == self.backbuffer_w && h == self.backbuffer_h {
            return;
        }
        // SAFETY: 未持有额外 backbuffer 引用时安全重建交换链后台缓冲尺寸。
        if unsafe {
            self.swap_chain
                .ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
        }
        .is_ok()
        {
            self.backbuffer_w = w;
            self.backbuffer_h = h;
        }
    }

    fn present_nv12(&mut self, pb: &PixelBuffer) {
        let w = pb.width();
        let h = pb.height();
        if w < 2 || h < 2 {
            return;
        }
        if self.present_via_video_processor(pb).is_err() {
            self.present_via_bgra_fallback(pb);
        }
    }

    fn present_via_video_processor(&mut self, pb: &PixelBuffer) -> Result<(), windows::core::Error> {
        let Some(vdev) = self.video_device.as_ref().cloned() else {
            return Err(windows::core::Error::empty());
        };
        let Some(vctx) = self.video_ctx.as_ref().cloned() else {
            return Err(windows::core::Error::empty());
        };
        let sw = pb.width();
        let sh = pb.height();

        let need_rebuild_vp = self
            .vp_in_tex
            .as_ref()
            .is_none_or(|(tw, th, _, _)| *tw != sw || *th != sh);
        if need_rebuild_vp || self.vp_enum.is_none() || self.vp.is_none() {
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: sw,
                InputHeight: sh,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: self.backbuffer_w.max(2),
                OutputHeight: self.backbuffer_h.max(2),
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            // SAFETY: 构建匹配当前视频尺寸的 D3D11 视频处理器枚举器。
            let vp_enum = unsafe { vdev.CreateVideoProcessorEnumerator(&content) }?;
            // SAFETY: 从枚举器创建标准硬件视频处理器实例（索引 0）。
            let vp = unsafe { vdev.CreateVideoProcessor(&vp_enum, 0) }?;

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: sw,
                Height: sh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            // SAFETY: 创建支持动态 CPU 写入的 NV12 纹理用于上传解码帧。
            unsafe { self.device.CreateTexture2D(&tex_desc, None, Some(&mut tex)) }?;
            let tex = tex.ok_or_else(windows::core::Error::empty)?;

            let mut iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut iv = None;
            // SAFETY: 为刚创建的 NV12 纹理创建输入视图。
            unsafe {
                vdev.CreateVideoProcessorInputView(&tex, &vp_enum, &mut iv_desc as *const _ as *const _, Some(&mut iv))
            }?;
            let iv = iv.ok_or_else(windows::core::Error::empty)?;

            self.vp_enum = Some(vp_enum);
            self.vp = Some(vp);
            self.vp_in_tex = Some((sw, sh, tex, iv));
        }

        let Some(vp_enum) = self.vp_enum.as_ref() else {
            return Err(windows::core::Error::empty());
        };
        let Some(vp) = self.vp.as_ref() else {
            return Err(windows::core::Error::empty());
        };
        let Some((_, _, tex, iv)) = self.vp_in_tex.as_ref() else {
            return Err(windows::core::Error::empty());
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `D3D11_USAGE_DYNAMIC` 纹理使用 `D3D11_MAP_WRITE`（注意 `D3D11_MAP_WRITE_DISCARD` 仅在某些 NV12 驱动受限，`D3D11_MAP_WRITE` / `DISCARD` 需匹配；若失败则回退 BGRA）。
        unsafe { self.ctx.Map(tex, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped)) }?;
        if !mapped.pData.is_null() {
            let pitch = mapped.RowPitch as usize;
            let h = sh as usize;
            let w = sw as usize;
            let total_rows = h + h / 2;
            // SAFETY: 驱动保证 `pData` 至少覆盖 `pitch * (h + h/2)` 字节直至 `Unmap`。
            let dst = unsafe { std::slice::from_raw_parts_mut(mapped.pData.cast::<u8>(), pitch * total_rows) };
            pb.with_planes(|y_plane, uv_plane| {
                for row in 0..h {
                    dst[row * pitch..row * pitch + w].copy_from_slice(&y_plane[row * w..(row + 1) * w]);
                }
                let uv_base = pitch * h;
                for row in 0..(h / 2) {
                    dst[uv_base + row * pitch..uv_base + row * pitch + w]
                        .copy_from_slice(&uv_plane[row * w..(row + 1) * w]);
                }
            });
        }
        // SAFETY: 与 `Map` 成对解锁 NV12 纹理。
        unsafe { self.ctx.Unmap(tex, 0) };

        // SAFETY: 获取交换链第 0 号后台缓冲纹理。
        let backbuffer: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0) }?;
        let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut ov = None;
        // SAFETY: 创建临时输出视图绑定到当前后台缓冲。
        unsafe {
            vdev.CreateVideoProcessorOutputView(&backbuffer, vp_enum, &ov_desc as *const _ as *const _, Some(&mut ov))
        }?;
        let ov = ov.ok_or_else(windows::core::Error::empty)?;

        let src_rect = RECT {
            left: 0,
            top: 0,
            right: sw as i32,
            bottom: sh as i32,
        };
        let dst_rect = aspect_fit_win_rect(sw, sh, self.backbuffer_w, self.backbuffer_h);
        // SAFETY: 先清黑底（保证留白黑边纯净），再设置源/目标矩形并执行 NV12->BGRA GPU Blit。
        unsafe {
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            if self
                .device
                .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
                .is_ok()
                && let Some(rtv) = rtv
            {
                self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
            vctx.VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&src_rect));
            vctx.VideoProcessorSetStreamDestRect(vp, 0, true, Some(&dst_rect));
            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                pInputSurface: ManuallyDrop::new(Some(iv.clone())),
                ..Default::default()
            }];
            let blt_res = vctx.VideoProcessorBlt(vp, &ov, 0, &streams);
            // 释放手工包裹在 `ManuallyDrop` 中的 COM 克隆引用，避免泄漏。
            for s in streams {
                drop(ManuallyDrop::into_inner(s.pInputSurface));
                drop(ManuallyDrop::into_inner(s.pInputSurfaceRight));
            }
            blt_res?;
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
        }
        Ok(())
    }

    fn present_via_bgra_fallback(&mut self, pb: &PixelBuffer) {
        let dst = aspect_fit_win_rect(pb.width(), pb.height(), self.backbuffer_w, self.backbuffer_h);
        let tw = ((dst.right - dst.left).max(2) as u32).min(u32::from(u16::MAX)) as u16;
        let th = ((dst.bottom - dst.top).max(2) as u32).min(u32::from(u16::MAX)) as u16;
        let Some(rgb) = pb.to_rgb24_scaled(tw, th) else {
            return;
        };
        let mut bgra = vec![0u8; usize::from(tw) * usize::from(th) * 4];
        for (src, chunk) in rgb.as_chunks::<3>().0.iter().zip(bgra.as_chunks_mut::<4>().0) {
            chunk[0] = src[2];
            chunk[1] = src[1];
            chunk[2] = src[0];
            chunk[3] = 255;
        }

        let bw = u32::from(tw);
        let bh = u32::from(th);
        if self
            .fallback_bgra
            .as_ref()
            .is_none_or(|(cw, ch, _)| *cw != bw || *ch != bh)
        {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: bw,
                Height: bh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            // SAFETY: 创建临时默认 BGRA 纹理。
            if unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.is_ok()
                && let Some(tex) = tex
            {
                self.fallback_bgra = Some((bw, bh, tex));
            }
        }
        let Some((_, _, tex)) = self.fallback_bgra.as_ref() else {
            return;
        };
        // SAFETY: 上传 BGRA 子资源并区域拷贝到后台缓冲中心目标矩形，随后立即呈现。
        unsafe {
            self.ctx
                .UpdateSubresource(tex, 0, None, bgra.as_ptr().cast(), bw * 4, 0);
            if let Ok(backbuffer) = self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) {
                let mut rtv: Option<ID3D11RenderTargetView> = None;
                if self
                    .device
                    .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
                    .is_ok()
                    && let Some(rtv) = rtv
                {
                    self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                }
                let src_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: bw,
                    bottom: bh,
                    back: 1,
                };
                self.ctx.CopySubresourceRegion(
                    &backbuffer,
                    0,
                    dst.left.max(0) as u32,
                    dst.top.max(0) as u32,
                    0,
                    tex,
                    0,
                    Some(&src_box),
                );
                let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
            }
        }
    }
}

fn aspect_fit_win_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> RECT {
    let dw = f64::from(dst_w.max(1));
    let dh = f64::from(dst_h.max(1));
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));
    let scale = (dw / sw).min(dh / sh);
    let fit_w = (sw * scale).round().clamp(1.0, dw) as i32;
    let fit_h = (sh * scale).round().clamp(1.0, dh) as i32;
    let left = ((dst_w as i32) - fit_w) / 2;
    let top = ((dst_h as i32) - fit_h) / 2;
    RECT {
        left,
        top,
        right: left + fit_w,
        bottom: top + fit_h,
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: 读取挂载到 `GWLP_USERDATA` 的线程局部窗口状态指针。
    let ptr = unsafe { GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA) };
    let data = if ptr != 0 {
        // SAFETY: 指针由窗口线程创建并只在 `WM_DESTROY` 清零后才释放。
        Some(unsafe { &*(ptr as *const WindowUserData) })
    } else {
        None
    };

    match msg {
        WM_CLOSE => {
            if let Some(d) = data
                && let Ok(mut cb) = d.shared.on_close.lock()
            {
                cb();
            }
            // SAFETY: 关闭销毁原生窗口；后续 `WM_DESTROY` 会发出 `WM_QUIT`。
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_MOVE | WM_SIZE | WM_ACTIVATE | WM_DPICHANGED => {
            if let Some(d) = data {
                d.publish_geometry(hwnd);
            }
            // SAFETY: 其余布局/激活处理交由系统默认过程。
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_DESTROY => {
            // SAFETY: 投递退出消息结束所属渲染窗口线程循环。
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: 标准默认消息分发。
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn set_window_content_size(hwnd: HWND, width_pt: u32, height_pt: u32) {
    // SAFETY: 读取窗口当前有效 DPI 与样式，换算所需外框尺寸。
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = f64::from(dpi) / 96.0;
        let phys_w = (f64::from(width_pt.max(160)) * scale).round() as i32;
        let phys_h = (f64::from(height_pt.max(120)) * scale).round() as i32;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: phys_w,
            bottom: phys_h,
        };
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_STYLE) as u32);
        let ex_style =
            WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn toggle_fullscreen(hwnd: HWND, user_data: &mut WindowUserData, fullscreen: bool) {
    if user_data.fullscreen == fullscreen {
        return;
    }
    // SAFETY: 通过无边框覆盖当前显示器区域切换无闪烁全屏模式，并在退出时恢复原始样式与位置。
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_STYLE) as u32);
        if fullscreen {
            user_data.saved_style = style;
            user_data.saved_placement.length = size_of::<WINDOWPLACEMENT>() as u32;
            let _ = GetWindowPlacement(hwnd, &mut user_data.saved_placement);
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let rc = mi.rcMonitor;
                let next_style = WINDOW_STYLE((style.0 & !WS_OVERLAPPEDWINDOW.0) | WS_POPUP.0 | WS_VISIBLE.0);
                SetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                    next_style.0 as isize,
                );
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                user_data.fullscreen = true;
            }
        } else {
            let restore_style = if user_data.saved_style.0 != 0 {
                user_data.saved_style
            } else {
                WS_OVERLAPPEDWINDOW | WS_VISIBLE
            };
            SetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                restore_style.0 as isize,
            );
            let _ = SetWindowPlacement(hwnd, &user_data.saved_placement);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
            user_data.fullscreen = false;
        }
    }
    user_data.publish_geometry(hwnd);
}

fn run_window_thread(
    title: String,
    width_pt: u32,
    height_pt: u32,
    shared: Arc<WindowShared>,
    cmd_rx: mpsc::Receiver<RenderCommand>,
    ready_tx: mpsc::SyncSender<Result<(), RenderError>>,
) {
    // SAFETY: 启用本渲染窗口线程 Per-Monitor-V2 DPI 感知。
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    // SAFETY: 注册类并在本线程创建原生 Win32 窗口（保证 HWND 创建/消息泵/销毁在同一线程）。
    let (hwnd, bg_brush): (HWND, HBRUSH) = unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(Err(RenderError::CreateFailed));
            return;
        };
        let brush = CreateSolidBrush(COLORREF(0));
        let class_name = w!("TogetherVideoWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: module.into(),
            hbrBackground: brush,
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            let _ = DeleteObject(brush.into());
            let _ = ready_tx.send(Err(RenderError::CreateFailed));
            return;
        }
        let wtitle = HSTRING::from(title);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width_pt.max(160) as i32,
            bottom: height_pt.max(120) as i32,
        };
        let _ = AdjustWindowRectExForDpi(&mut rect, WS_OVERLAPPEDWINDOW, false, WS_EX_APPWINDOW, 96);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            &wtitle,
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            let _ = DeleteObject(brush.into());
            let _ = ready_tx.send(Err(RenderError::CreateFailed));
            return;
        };
        (hwnd, brush)
    };

    let mut user_data = Box::new(WindowUserData {
        shared: Arc::clone(&shared),
        fullscreen: false,
        saved_style: WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        saved_placement: WINDOWPLACEMENT::default(),
    });
    // SAFETY: 挂载 `user_data` 指针到当前线程拥有的 `hwnd`，并在销毁前清零回收。
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            (&raw mut *user_data) as isize,
        );
    }
    if let Ok(mut guard) = shared.hwnd_raw.lock() {
        *guard = Some(hwnd.0 as isize);
    }

    let mut presenter = match D3dPresenter::new(hwnd, width_pt, height_pt) {
        Ok(p) => p,
        Err(e) => {
            // SAFETY: 初始化失败时解绑用户数据并销毁窗口及画刷。
            unsafe {
                SetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                let _ = DeleteObject(bg_brush.into());
            }
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    // SAFETY: 按窗口实际 DPI 调整客户区尺寸并显示（不强制抢焦点）。
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    set_window_content_size(hwnd, width_pt, height_pt);
    presenter.resize_if_needed(hwnd);
    user_data.publish_geometry(hwnd);
    let _ = ready_tx.send(Ok(()));

    let mut msg = MSG::default();
    let mut running = true;
    while running {
        // SAFETY: 清空当前挂起的 Win32 窗口消息。
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                running = false;
                break;
            }
            // SAFETY: 分发当前窗口消息。
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !running {
            break;
        }

        let mut latest_frame: Option<PixelBuffer> = None;
        loop {
            match cmd_rx.try_recv() {
                Ok(RenderCommand::Frame(pb)) => latest_frame = Some(pb),
                Ok(RenderCommand::Focus) => {
                    // SAFETY: 若最小化先恢复，再置为前景窗口。
                    unsafe {
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                    user_data.publish_geometry(hwnd);
                }
                Ok(RenderCommand::SetContentSize { width_pt, height_pt }) => {
                    set_window_content_size(hwnd, width_pt, height_pt);
                    presenter.resize_if_needed(hwnd);
                    user_data.publish_geometry(hwnd);
                }
                Ok(RenderCommand::SetFullscreen(fs)) => {
                    toggle_fullscreen(hwnd, &mut user_data, fs);
                    presenter.resize_if_needed(hwnd);
                }
                Ok(RenderCommand::Shutdown) => {
                    running = false;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    running = false;
                    break;
                }
            }
        }

        if let Some(pb) = latest_frame {
            presenter.resize_if_needed(hwnd);
            presenter.present_nv12(&pb);
        } else if running {
            thread::sleep(Duration::from_millis(4));
        }
    }

    if let Ok(mut guard) = shared.hwnd_raw.lock() {
        *guard = None;
    }
    drop(presenter);
    // SAFETY: 清理 `GWLP_USERDATA` 后销毁原生窗口并释放背景画刷。
    unsafe {
        SetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(bg_brush.into());
    }
}

/// 基于 Windows Win32 + D3D11 SwapChain 的原生视频渲染窗口。
pub struct VideoWindow {
    shared: Arc<WindowShared>,
    cmd_tx: mpsc::SyncSender<RenderCommand>,
    thread: Option<JoinHandle<()>>,
}

impl VideoWindow {
    /// 创建指定逻辑点尺寸的 Windows 原生视频渲染窗口。
    pub fn new(
        title: &str,
        width_pt: u32,
        height_pt: u32,
        on_close: impl FnMut() + Send + 'static,
    ) -> Result<Self, RenderError> {
        Self::new_with_callbacks(title, width_pt, height_pt, on_close, |_| {})
    }

    /// 创建 Windows 原生视频渲染窗口并监听关闭与几何/焦点/全屏变化。
    pub fn new_with_callbacks(
        title: &str,
        width_pt: u32,
        height_pt: u32,
        on_close: impl FnMut() + Send + 'static,
        on_geometry: impl FnMut(WindowGeometry) + Send + 'static,
    ) -> Result<Self, RenderError> {
        let shared = Arc::new(WindowShared {
            latest_geom: Mutex::new(None),
            frames_enqueued: AtomicU64::new(0),
            hwnd_raw: Mutex::new(None),
            on_close: Mutex::new(Box::new(on_close)),
            on_geom: Mutex::new(Box::new(on_geometry)),
        });
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(16);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let shared_worker = Arc::clone(&shared);
        let title = title.to_owned();

        let thread = thread::Builder::new()
            .name("together-win-render".into())
            .spawn(move || run_window_thread(title, width_pt, height_pt, shared_worker, cmd_rx, ready_tx))
            .map_err(|_| RenderError::CreateFailed)?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                shared,
                cmd_tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = cmd_tx.try_send(RenderCommand::Shutdown);
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = cmd_tx.try_send(RenderCommand::Shutdown);
                let _ = thread.join();
                Err(RenderError::CreateFailed)
            }
        }
    }

    fn wake_window(&self) {
        if let Ok(guard) = self.shared.hwnd_raw.lock()
            && let Some(raw) = *guard
        {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            // SAFETY: 异步投递空唤醒消息以使窗口泵立即检查命令通道。
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TOGETHER_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// 将解码后的 NV12 像素缓冲提交至 D3D11 SwapChain 渲染。
    pub fn enqueue(&self, buffer: &PixelBuffer, _pts_ns: i64) {
        if self.cmd_tx.try_send(RenderCommand::Frame(buffer.clone())).is_ok() {
            self.shared.frames_enqueued.fetch_add(1, Ordering::Relaxed);
            self.wake_window();
        }
    }

    /// 已成功提交到渲染队列的视频帧数。
    pub fn frames_enqueued(&self) -> u64 {
        self.shared.frames_enqueued.load(Ordering::Acquire)
    }

    /// 将渲染窗口前置并获取前景输入焦点。
    pub fn focus(&self) {
        let _ = self.cmd_tx.try_send(RenderCommand::Focus);
        self.wake_window();
    }

    /// 调整渲染窗口内容区逻辑点尺寸。
    pub fn set_content_size(&self, width_pt: u32, height_pt: u32) {
        let _ = self
            .cmd_tx
            .try_send(RenderCommand::SetContentSize { width_pt, height_pt });
        self.wake_window();
    }

    /// 切换 Windows 无边框全屏视图模式。
    pub fn set_fullscreen(&self, fullscreen: bool) {
        let _ = self.cmd_tx.try_send(RenderCommand::SetFullscreen(fullscreen));
        self.wake_window();
    }

    /// 读取最近一次观测到的桌面坐标系窗口内容区几何位置与激活状态。
    pub fn geometry(&self) -> Option<WindowGeometry> {
        self.shared.latest_geom.lock().ok().and_then(|g| *g)
    }
}

impl Drop for VideoWindow {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(RenderCommand::Shutdown);
        self.wake_window();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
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
