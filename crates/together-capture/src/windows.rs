// SPDX-License-Identifier: GPL-3.0-only
// Design informed by CrossDesk apps/desktop/src/platform/windows/screen_capturer/screen_capturer_wgc.cpp & screen_capturer_dxgi.cpp @ cc2ca42098e8746444861beabdebfde8bba3d542; no code copied.

//! Windows 低延迟屏幕采集（优先 Windows Graphics Capture，不支持时自动回退 DXGI Desktop Duplication）。

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use together_media::{PixelBuffer, now_ns};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DEVMODEW, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetDC, GetMonitorInfoW,
    HDC, HMONITOR, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, MONITORINFOF_PRIMARY, SW_RESTORE,
    SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HRESULT, Interface, PCWSTR, PWSTR};

use crate::{CapturableWindow, CaptureConfig, CaptureError, DisplayInfo};

/// 采集到的单帧画面（NV12 像素缓冲）。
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

#[derive(Clone)]
struct WinMonitor {
    hmonitor: isize,
    device_name: [u16; 32],
    rect: RECT,
    info: DisplayInfo,
}

fn stable_display_id(device_name: &[u16; 32], fallback_index: u32) -> u32 {
    let mut hash = 0x811C_9DC5u32;
    for &unit in device_name {
        if unit == 0 {
            break;
        }
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { fallback_index + 1 } else { hash }
}

unsafe extern "system" fn enum_monitor_cb(hmonitor: HMONITOR, _hdc: HDC, _rect: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` 指向在 `enum_monitors()` 栈上存活且单线程访问的 `Vec<WinMonitor>`。
    let list = unsafe { &mut *(lparam.0 as *mut Vec<WinMonitor>) };
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `hmonitor` 由 `EnumDisplayMonitors` 提供，`mi` 结构体已设置 `cbSize`。
    let ok = unsafe { GetMonitorInfoW(hmonitor, (&raw mut mi).cast()) };
    if !ok.as_bool() {
        return BOOL(1);
    }

    let mut dm = DEVMODEW::default();
    dm.dmSize = size_of::<DEVMODEW>() as u16;
    // SAFETY: 读取当前显示器物理分辨率设置；失败时回退到监视器逻辑矩形宽高。
    let has_mode =
        unsafe { EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &raw mut dm) }.as_bool();

    let rc = mi.monitorInfo.rcMonitor;
    let phys_w = if has_mode && dm.dmPelsWidth > 0 {
        dm.dmPelsWidth
    } else {
        (rc.right - rc.left).max(1) as u32
    };
    let phys_h = if has_mode && dm.dmPelsHeight > 0 {
        dm.dmPelsHeight
    } else {
        (rc.bottom - rc.top).max(1) as u32
    };

    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    // SAFETY: 只读查询显示器有效 DPI；不支持时保留默认 96 DPI。
    let _ = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = f64::from(dpi_x.max(96)) / 96.0;
    let pt_w = ((f64::from(phys_w) / scale).round() as u32).max(1);
    let pt_h = ((f64::from(phys_h) / scale).round() as u32).max(1);

    let id = stable_display_id(&mi.szDevice, list.len() as u32);
    list.push(WinMonitor {
        hmonitor: hmonitor.0 as isize,
        device_name: mi.szDevice,
        rect: rc,
        info: DisplayInfo {
            id,
            pixel_width: phys_w,
            pixel_height: phys_h,
            point_width: pt_w,
            point_height: pt_h,
            is_main: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
        },
    });
    BOOL(1)
}

fn enum_monitors() -> Vec<WinMonitor> {
    let mut monitors: Vec<WinMonitor> = Vec::new();
    let ptr = (&raw mut monitors) as isize;
    // SAFETY: `EnumDisplayMonitors` 在返回前同步调用回调，不会保留 `ptr`。
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(enum_monitor_cb), LPARAM(ptr)) };
    monitors
}

/// 检查当前进程是否具备 Windows 屏幕采集可用显示器。
pub fn preflight_permission() -> bool {
    !enum_monitors().is_empty()
}

/// Windows 交互会话无需弹窗授权，直接探测可用显示器状态。
pub fn request_permission() -> bool {
    preflight_permission()
}

/// 枚举当前 Windows 活跃显示器列表与物理/逻辑分辨率。
pub fn list_displays() -> Result<Vec<DisplayInfo>, CaptureError> {
    Ok(enum_monitors().into_iter().map(|m| m.info).collect())
}

struct EnumWindowsCtx {
    self_pid: u32,
    windows: Vec<CapturableWindow>,
}

fn process_image_basename(pid: u32) -> Option<String> {
    // SAFETY: 仅以只读限制权限查询进程可执行文件名，完成后配对关闭句柄。
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` 可写且 `len` 准确传递可用字符容量。
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    // SAFETY: 与上方 `OpenProcess` 配对关闭进程句柄。
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_err() || len == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let base = path.rsplit('\\').next().unwrap_or(&path);
    Some(
        base.strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".EXE"))
            .unwrap_or(base)
            .to_owned(),
    )
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` 指向 `list_windows()` 栈上的 `EnumWindowsCtx`，仅在同步回调期内有效。
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumWindowsCtx) };
    if ctx.windows.len() >= 64 {
        return BOOL(0);
    }
    // SAFETY: 只读查询窗口可见性与工具窗口扩展样式。
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    if !visible {
        return BOOL(1);
    }
    // SAFETY: 读取扩展样式过滤非应用栏工具窗。
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }
    let mut cloaked = 0u32;
    // SAFETY: 过滤虚拟桌面隐藏（cloaked）的 UWP/后台窗口。
    if unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) }.is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let mut pid = 0u32;
    // SAFETY: 查询窗口宿主进程 ID 过滤本进程自身窗口。
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == ctx.self_pid {
        return BOOL(1);
    }

    let mut rc = RECT::default();
    // SAFETY: 读取窗口屏幕矩形尺寸。
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return BOOL(1);
    }
    let w = (rc.right - rc.left).max(0) as u32;
    let h = (rc.bottom - rc.top).max(0) as u32;
    if w < 80 || h < 60 {
        return BOOL(1);
    }

    // SAFETY: 读取窗口标题文本，过滤空标题占位窗口。
    let title_len = unsafe { GetWindowTextLengthW(hwnd) };
    if title_len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (title_len as usize).min(255) + 1];
    // SAFETY: `buf` 已分配 `title_len + 1` 个 UTF-16 单元。
    let read = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if read <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..read as usize]);
    let app_name = process_image_basename(pid).unwrap_or_else(|| "Windows".into());
    let wid = hwnd.0 as usize as u32;
    if wid == 0 {
        return BOOL(1);
    }
    ctx.windows.push(CapturableWindow {
        window_id: wid,
        app_name,
        title,
        width: w,
        height: h,
        on_screen: true,
    });
    BOOL(1)
}

/// 枚举当前 Windows 桌面可见顶层窗口列表（最多 64 个）。
pub fn list_windows() -> Result<Vec<CapturableWindow>, CaptureError> {
    // SAFETY: 只读获取当前进程 PID。
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut ctx = EnumWindowsCtx {
        self_pid,
        windows: Vec::with_capacity(16),
    };
    let ptr = (&raw mut ctx) as isize;
    // SAFETY: `EnumWindows` 在返回前同步完成全部枚举回调。
    let _ = unsafe { EnumWindows(Some(enum_window_cb), LPARAM(ptr)) };
    Ok(ctx.windows)
}

/// 激活并前置指定 Windows 窗口（`window_id` 为 USER `HWND` 低 32 位句柄值）。
pub fn activate_window(window_id: u32) -> Result<(), CaptureError> {
    if window_id == 0 {
        return Err(CaptureError::WindowNotFound);
    }
    let hwnd = HWND(window_id as usize as *mut std::ffi::c_void);
    // SAFETY: 校验窗口仍存在，最小化时恢复并前置为前景窗口。
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(CaptureError::WindowNotFound);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if !SetForegroundWindow(hwnd).as_bool() {
            return Err(CaptureError::WindowNotFound);
        }
    }
    Ok(())
}

struct ComGuard;

impl ComGuard {
    fn enter() -> Self {
        // SAFETY: 在当前工作线程初始化多线程 COM/WinRT 单元；析构时成对反初始化。
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: 与 `ComGuard::enter` 中的 `CoInitializeEx` 配对释放。
        unsafe { CoUninitialize() }
    }
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), CaptureError> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let mut ctx = None;
        // SAFETY: 参数指针均有效且生命周期限本函数栈。
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
        };
        if res.is_ok()
            && let (Some(d), Some(c)) = (device, ctx)
        {
            return Ok((d, c));
        }
    }
    Err(CaptureError::Os(
        "failed to create D3D11 device for screen capture".into(),
    ))
}

struct StagingSurface {
    tex: ID3D11Texture2D,
    width: u32,
    height: u32,
}

impl StagingSurface {
    fn ensure(&mut self, device: &ID3D11Device, width: u32, height: u32) -> Result<(), CaptureError> {
        if self.width == width && self.height == height {
            return Ok(());
        }
        *self = Self::new(device, width, height)?;
        Ok(())
    }

    fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self, CaptureError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        // SAFETY: `desc` 完整初始化且输出指针有效。
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| CaptureError::Os(format!("CreateTexture2D staging failed: {e}")))?;
        let tex = tex.ok_or_else(|| CaptureError::Os("CreateTexture2D returned null".into()))?;
        Ok(Self { tex, width, height })
    }
}

fn readback_bgra_to_nv12(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    staging: &mut Option<StagingSurface>,
    src_tex: &ID3D11Texture2D,
    dst_w: u32,
    dst_h: u32,
) -> Option<PixelBuffer> {
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `src_desc` 为栈上可写描述符。
    unsafe { src_tex.GetDesc(&mut src_desc) };
    if src_desc.Width == 0 || src_desc.Height == 0 {
        return None;
    }
    if let Some(surface) = staging.as_mut() {
        surface.ensure(device, src_desc.Width, src_desc.Height).ok()?;
    } else {
        *staging = Some(StagingSurface::new(device, src_desc.Width, src_desc.Height).ok()?);
    }
    let stage = staging.as_ref()?;
    // SAFETY: 同设备上下文上的同格式同尺寸 GPU->Staging 拷贝。
    unsafe { ctx.CopyResource(&stage.tex, src_tex) };

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: 映射 staging 纹理只读，随后在同一作用域内保证调用 `Unmap`。
    unsafe { ctx.Map(&stage.tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.ok()?;
    let result = if mapped.pData.is_null() {
        None
    } else {
        let stride = mapped.RowPitch as usize;
        let len = stride.checked_mul(src_desc.Height as usize)?;
        // SAFETY: D3D11 保证 `pData` 至少覆盖 `RowPitch * Height` 字节直至 `Unmap`。
        let slice = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), len) };
        let out_w = (if dst_w > 0 { dst_w } else { src_desc.Width }).max(2) & !1;
        let out_h = (if dst_h > 0 { dst_h } else { src_desc.Height }).max(2) & !1;
        PixelBuffer::from_bgra32_scaled(src_desc.Width, src_desc.Height, slice, stride, out_w, out_h)
    };
    // SAFETY: 配对释放上方的 `Map` 锁。
    unsafe { ctx.Unmap(&stage.tex, 0) };
    result
}

struct WgcPipeline {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    _winrt_device: IDirect3DDevice,
    staging: Option<StagingSurface>,
    last_size: SizeInt32,
}

impl WgcPipeline {
    fn create(
        device: &ID3D11Device,
        monitor: &WinMonitor,
        window_id: Option<u32>,
        queue_depth: u32,
        show_cursor: bool,
    ) -> Result<Self, CaptureError> {
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| CaptureError::Os(format!("cast IDXGIDevice failed: {e}")))?;
        // SAFETY: `dxgi_device` 来自有效的 `ID3D11Device`。
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| CaptureError::Os(format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}")))?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| CaptureError::Os(format!("cast IDirect3DDevice failed: {e}")))?;

        let interop: IGraphicsCaptureItemInterop = windows::core::factory::<GraphicsCaptureItem, _>()
            .map_err(|e| CaptureError::Os(format!("WGC GraphicsCaptureItem factory unavailable: {e}")))?;
        let item: GraphicsCaptureItem = if let Some(wid) = window_id.filter(|&w| w != 0) {
            let hwnd = HWND(wid as usize as *mut std::ffi::c_void);
            // SAFETY: 校验目标 HWND 存活后构造单窗口 `GraphicsCaptureItem`。
            if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
                return Err(CaptureError::WindowNotFound);
            }
            // SAFETY: `hwnd` 刚刚验证为有效顶层窗口句柄。
            unsafe { interop.CreateForWindow(hwnd) }.map_err(|_| CaptureError::WindowNotFound)?
        } else {
            let hmon = HMONITOR(monitor.hmonitor as *mut std::ffi::c_void);
            // SAFETY: `hmon` 为 `EnumDisplayMonitors` 返回的有效显示器句柄。
            unsafe { interop.CreateForMonitor(hmon) }
                .map_err(|e| CaptureError::Os(format!("WGC CreateForMonitor failed: {e}")))?
        };

        let size = item
            .Size()
            .map_err(|e| CaptureError::Os(format!("GraphicsCaptureItem::Size failed: {e}")))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            queue_depth.clamp(2, 8) as i32,
            size,
        )
        .map_err(|e| CaptureError::Os(format!("CreateFreeThreaded failed: {e}")))?;

        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| CaptureError::Os(format!("CreateCaptureSession failed: {e}")))?;
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        let _ = session.SetIsBorderRequired(false);

        let notify_flag = Arc::new(AtomicBool::new(false));
        let notify_cb = Arc::clone(&notify_flag);
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, windows_core::IInspectable>::new(move |_, _| {
            notify_cb.store(true, Ordering::Release);
            Ok(())
        });
        let _ = pool.FrameArrived(&handler);

        session
            .StartCapture()
            .map_err(|e| CaptureError::Os(format!("WGC StartCapture failed: {e}")))?;

        Ok(Self {
            pool,
            session,
            _winrt_device: winrt_device,
            staging: None,
            last_size: size,
        })
    }

    fn poll_frame(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        out_w: u32,
        out_h: u32,
    ) -> Result<Option<(PixelBuffer, u64)>, CaptureError> {
        let mut latest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            latest = Some(frame);
        }
        let Some(frame) = latest else {
            return Ok(None);
        };
        if let Ok(content_size) = frame.ContentSize()
            && content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != self.last_size.Width || content_size.Height != self.last_size.Height)
        {
            self.last_size = content_size;
            let _ = self.pool.Recreate(
                &self._winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                3,
                content_size,
            );
        }
        let surface = frame
            .Surface()
            .map_err(|e| CaptureError::Os(format!("WGC Frame::Surface failed: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| CaptureError::Os(format!("WGC cast IDirect3DDxgiInterfaceAccess failed: {e}")))?;
        // SAFETY: `surface` 由 D3D11 WGC 帧池创建，其底层接口支持 `ID3D11Texture2D`。
        let tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .map_err(|e| CaptureError::Os(format!("WGC GetInterface<ID3D11Texture2D> failed: {e}")))?;
        let ts_ns = frame
            .SystemRelativeTime()
            .map(|t| (t.Duration.max(0) as u64).saturating_mul(100))
            .unwrap_or_else(|_| now_ns());
        let pb = readback_bgra_to_nv12(device, ctx, &mut self.staging, &tex, out_w, out_h);
        let _ = frame.Close();
        Ok(pb.map(|buffer| (buffer, ts_ns)))
    }
}

impl Drop for WgcPipeline {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct DxgiPipeline {
    dupl: IDXGIOutputDuplication,
    staging: Option<StagingSurface>,
}

impl DxgiPipeline {
    fn create(device: &ID3D11Device, monitor: &WinMonitor) -> Result<Self, CaptureError> {
        // SAFETY: 标准 DXGI 1.1 工厂创建。
        let factory: IDXGIFactory1 =
            unsafe { CreateDXGIFactory1() }.map_err(|e| CaptureError::Os(format!("CreateDXGIFactory1 failed: {e}")))?;
        let mut adapter_idx = 0u32;
        loop {
            // SAFETY: 按索引枚举适配器和输出直到返回错误。
            let Ok(adapter): Result<IDXGIAdapter1, _> = (unsafe { factory.EnumAdapters1(adapter_idx) }) else {
                break;
            };
            adapter_idx += 1;
            let mut out_idx = 0u32;
            loop {
                // SAFETY: 按索引枚举 DXGI 输出。
                let Ok(output) = (unsafe { adapter.EnumOutputs(out_idx) }) else {
                    break;
                };
                out_idx += 1;
                // SAFETY: 查询 `DXGI_OUTPUT_DESC` 以匹配目标显示器 `DeviceName`。
                let Ok(desc) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if desc.DeviceName == monitor.device_name {
                    let output1: IDXGIOutput1 = output
                        .cast()
                        .map_err(|e| CaptureError::Os(format!("cast IDXGIOutput1 failed: {e}")))?;
                    // SAFETY: `device` 与该输出共享同一 DXGI 会话，创建桌面复制接口。
                    let dupl = unsafe { output1.DuplicateOutput(device) }
                        .map_err(|e| CaptureError::Os(format!("DXGI DuplicateOutput failed: {e}")))?;
                    return Ok(Self { dupl, staging: None });
                }
            }
        }
        Err(CaptureError::DisplayNotFound)
    }

    fn poll_frame(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        out_w: u32,
        out_h: u32,
    ) -> Result<Option<(PixelBuffer, u64)>, HRESULT> {
        let mut info = Default::default();
        let mut resource = None;
        // SAFETY: 查询新帧资源；超时返回 `Ok(None)`，访问丢失交由外层重建。
        match unsafe { self.dupl.AcquireNextFrame(16, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => return Err(e.code()),
        }
        let pb = if let Some(res) = resource
            && let Ok(tex) = res.cast::<ID3D11Texture2D>()
        {
            readback_bgra_to_nv12(device, ctx, &mut self.staging, &tex, out_w, out_h)
        } else {
            None
        };
        // SAFETY: 每次 `AcquireNextFrame` 成功后必须立即成对调用 `ReleaseFrame`。
        let _ = unsafe { self.dupl.ReleaseFrame() };
        Ok(pb.map(|buffer| (buffer, now_ns())))
    }
}

fn capture_gdi_static_frame(monitor: &WinMonitor, out_w: u32, out_h: u32) -> Option<(PixelBuffer, u64)> {
    let src_w = (monitor.rect.right - monitor.rect.left).max(2) as i32;
    let src_h = (monitor.rect.bottom - monitor.rect.top).max(2) as i32;
    let out_w = out_w.max(2) & !1;
    let out_h = out_h.max(2) & !1;
    // SAFETY: 标准 GDI 桌面 DC 位块拷贝至 32-bit top-down DIB 后转换为 NV12。
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: src_w,
            biHeight: -src_h, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        };
        if bits.is_null() {
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, dib.into());
        let blt_ok = BitBlt(
            mem_dc,
            0,
            0,
            src_w,
            src_h,
            Some(screen_dc),
            monitor.rect.left,
            monitor.rect.top,
            SRCCOPY,
        )
        .is_ok();
        let pb = if blt_ok {
            let stride = (src_w as usize) * 4;
            let slice = std::slice::from_raw_parts(bits.cast::<u8>(), stride * (src_h as usize));
            PixelBuffer::from_bgra32_scaled(src_w as u32, src_h as u32, slice, stride, out_w, out_h)
        } else {
            None
        };
        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        pb.map(|buffer| (buffer, now_ns()))
    }
}

enum ActivePipeline {
    Wgc(WgcPipeline),
    Dxgi(DxgiPipeline),
}

fn run_capture_loop(
    config: CaptureConfig,
    monitor: WinMonitor,
    on_frame: Arc<Mutex<Box<dyn FnMut(CapturedFrame) + Send + 'static>>>,
    stop: Arc<AtomicBool>,
    ready_tx: mpsc::SyncSender<Result<(), CaptureError>>,
) {
    // SAFETY: 仅设置当前采集工作线程的 Per-Monitor V2 DPI 感知模式。
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _com = ComGuard::enter();

    let (device, ctx) = match create_d3d11_device() {
        Ok(pair) => pair,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let (out_w, out_h) = match (config.width, config.height) {
        (Some(w), Some(h)) if w >= 2 && h >= 2 => (w & !1, h & !1),
        _ => (monitor.info.pixel_width & !1, monitor.info.pixel_height & !1),
    };

    let mut pipeline = match WgcPipeline::create(
        &device,
        &monitor,
        config.window_id,
        config.queue_depth,
        config.show_cursor,
    ) {
        Ok(wgc) => ActivePipeline::Wgc(wgc),
        Err(wgc_err) => {
            if config.window_id.is_some_and(|w| w != 0) {
                let _ = ready_tx.send(Err(wgc_err));
                return;
            }
            tracing::debug!(%wgc_err, "WGC capture unavailable; falling back to DXGI Desktop Duplication");
            match DxgiPipeline::create(&device, &monitor) {
                Ok(dxgi) => ActivePipeline::Dxgi(dxgi),
                Err(dxgi_err) => {
                    let _ = ready_tx.send(Err(dxgi_err));
                    return;
                }
            }
        }
    };
    let _ = ready_tx.send(Ok(()));

    let interval = Duration::from_secs_f64(1.0 / f64::from(config.fps.clamp(1, 120)));
    let sequence = AtomicU64::new(0);
    let started_at = Instant::now();
    let mut gdi_fallback_sent = false;

    while !stop.load(Ordering::Acquire) {
        let tick_start = Instant::now();
        let mut captured = match &mut pipeline {
            ActivePipeline::Wgc(wgc) => wgc.poll_frame(&device, &ctx, out_w, out_h).ok().flatten(),
            ActivePipeline::Dxgi(dxgi) => match dxgi.poll_frame(&device, &ctx, out_w, out_h) {
                Ok(frame) => frame,
                Err(hr) if hr == DXGI_ERROR_ACCESS_LOST => {
                    if let Ok(rebuilt) = DxgiPipeline::create(&device, &monitor) {
                        *dxgi = rebuilt;
                    }
                    None
                }
                Err(_) => None,
            },
        };

        if captured.is_some() {
            gdi_fallback_sent = true;
        } else if !gdi_fallback_sent
            && config.window_id.is_none_or(|w| w == 0)
            && started_at.elapsed() >= Duration::from_millis(120)
        {
            captured = capture_gdi_static_frame(&monitor, out_w, out_h);
            gdi_fallback_sent = true;
        }

        if let Some((buffer, display_time_ns)) = captured {
            let received_ns = now_ns();
            let seq = sequence.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut cb) = on_frame.lock() {
                cb(CapturedFrame {
                    buffer,
                    display_time_ns,
                    received_ns,
                    sequence: seq,
                });
            }
        }

        let elapsed = tick_start.elapsed();
        if elapsed < interval {
            thread::sleep((interval - elapsed).min(Duration::from_millis(8)));
        }
    }
}

/// 运行中的 Windows 屏幕采集会话（WGC 优先、DXGI Desktop Duplication 自动回退）。
pub struct ScreenCapture {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ScreenCapture {
    /// 启动 Windows 屏幕采集会话并在接收帧时调用 `on_frame`。
    pub fn start(
        config: CaptureConfig,
        on_frame: impl FnMut(CapturedFrame) + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let monitors = enum_monitors();
        let monitor = match config.display_id {
            None | Some(0) => monitors
                .into_iter()
                .find(|m| m.info.is_main)
                .ok_or(CaptureError::DisplayNotFound)?,
            Some(id) => monitors
                .into_iter()
                .find(|m| m.info.id == id)
                .ok_or(CaptureError::DisplayNotFound)?,
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop_flag);
        let cb: Arc<Mutex<Box<dyn FnMut(CapturedFrame) + Send + 'static>>> = Arc::new(Mutex::new(Box::new(on_frame)));
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);

        let worker = thread::Builder::new()
            .name("together-win-capture".into())
            .spawn(move || run_capture_loop(config, monitor, cb, stop_worker, ready_tx))
            .map_err(|e| CaptureError::Os(format!("spawn capture worker failed: {e}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                stop_flag.store(true, Ordering::Release);
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = worker.join();
                Err(CaptureError::Timeout)
            }
        }
    }

    /// 显式停止采集并等待后台工作线程退出。
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

impl fmt::Debug for ScreenCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenCapture")
            .field("active", &!self.stop_flag.load(Ordering::Acquire))
            .finish()
    }
}
