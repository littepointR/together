// SPDX-License-Identifier: GPL-3.0-only

//! Windows IddCx 虚拟显示器控制通道（探测 `\\.\TogetherIddCx` 伴生驱动并下发插拔控制包）。

use std::fmt;

use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::w;

use crate::{
    VirtualDisplayBackendKind, VirtualDisplayError, VirtualDisplayInfo, VirtualDisplaySpec, VirtualDisplaySupport,
};

const IOCTL_TOGETHER_VD_PLUG: u32 = 0x0022_2004;
const IOCTL_TOGETHER_VD_UNPLUG: u32 = 0x0022_2008;

#[repr(C)]
struct IddPlugPayload {
    monitor_id: u32,
    width: u32,
    height: u32,
    refresh_hz: u32,
    hidpi: u32,
}

#[repr(C)]
struct IddPlugReply {
    assigned_display_id: u32,
}

fn open_iddcx_device() -> Result<HANDLE, windows::core::Error> {
    // SAFETY: 以读写方式打开本机安装的 `\\.\TogetherIddCx` UMDF2 IddCx 控制设备接口。
    unsafe {
        CreateFileW(
            w!(r"\\.\TogetherIddCx"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
}

pub(crate) fn probe_support() -> VirtualDisplaySupport {
    match open_iddcx_device() {
        Ok(h) => {
            // SAFETY: 探测成功，立即关闭测试句柄。
            unsafe {
                let _ = CloseHandle(h);
            }
            VirtualDisplaySupport {
                supported: true,
                backend: VirtualDisplayBackendKind::WindowsIddCx,
                driver_installed: true,
                detail: "TogetherIddCx UMDF2 virtual display driver available".into(),
            }
        }
        Err(_) => VirtualDisplaySupport {
            supported: true,
            backend: VirtualDisplayBackendKind::WindowsIddCx,
            driver_installed: false,
            detail: "TogetherIddCx driver not installed (requires companion IddCx driver)".into(),
        },
    }
}

pub(crate) struct PlatformHandle {
    device: HANDLE,
    monitor_id: u32,
}

// SAFETY: 内核文件句柄跨线程关闭或发送同步 `DeviceIoControl` 安全。
unsafe impl Send for PlatformHandle {}
// SAFETY: `DeviceIoControl` 与 `Drop::drop` 仅持独占所有权操作单一句柄。
unsafe impl Sync for PlatformHandle {}

impl PlatformHandle {
    pub(crate) fn create(id: u32, spec: &VirtualDisplaySpec) -> Result<(Self, VirtualDisplayInfo), VirtualDisplayError> {
        let device = open_iddcx_device().map_err(|_| VirtualDisplayError::DriverNotInstalled)?;
        let payload = IddPlugPayload {
            monitor_id: id,
            width: spec.width,
            height: spec.height,
            refresh_hz: spec.refresh_hz,
            hidpi: u32::from(spec.hidpi),
        };
        let mut reply = IddPlugReply {
            assigned_display_id: id,
        };
        let mut bytes = 0u32;
        // SAFETY: 输入/输出缓冲均为栈上完整初始化且尺寸匹配。
        let res = unsafe {
            DeviceIoControl(
                device,
                IOCTL_TOGETHER_VD_PLUG,
                Some((&raw const payload).cast()),
                size_of::<IddPlugPayload>() as u32,
                Some((&raw mut reply).cast()),
                size_of::<IddPlugReply>() as u32,
                Some(&mut bytes),
                None,
            )
        };
        if let Err(e) = res {
            // SAFETY: 失败时配对关闭已打开的驱动句柄。
            unsafe {
                let _ = CloseHandle(device);
            }
            return Err(VirtualDisplayError::Os(format!("IOCTL_TOGETHER_VD_PLUG failed: {e}")));
        }

        Ok((
            Self {
                device,
                monitor_id: id,
            },
            VirtualDisplayInfo {
                id,
                display_id: reply.assigned_display_id.max(1),
                name: spec.name.clone(),
                width: spec.width,
                height: spec.height,
                refresh_hz: spec.refresh_hz,
                hidpi: spec.hidpi,
            },
        ))
    }
}

impl Drop for PlatformHandle {
    fn drop(&mut self) {
        let mut bytes = 0u32;
        // SAFETY: 通知 IddCx 驱动移除虚拟显示器并关闭设备句柄。
        unsafe {
            let _ = DeviceIoControl(
                self.device,
                IOCTL_TOGETHER_VD_UNPLUG,
                Some((&raw const self.monitor_id).cast()),
                size_of::<u32>() as u32,
                None,
                0,
                Some(&mut bytes),
                None,
            );
            let _ = CloseHandle(self.device);
        }
    }
}

impl fmt::Debug for PlatformHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowsIddCxHandle")
            .field("monitor_id", &self.monitor_id)
            .finish()
    }
}
