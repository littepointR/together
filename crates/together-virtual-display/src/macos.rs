// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::{
    VirtualDisplayBackendKind, VirtualDisplayError, VirtualDisplayInfo, VirtualDisplaySpec, VirtualDisplaySupport,
};

static NEXT_SERIAL: AtomicU32 = AtomicU32::new(1);

unsafe extern "C" {
    fn together_vd_probe() -> i32;
    fn together_vd_create(
        name: *const c_char,
        logical_w: u32,
        logical_h: u32,
        refresh_hz: u32,
        hidpi: i32,
        serial_num: u32,
        out_display_id: *mut u32,
        out_code: *mut i32,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut c_void;
    fn together_vd_destroy(ptr: *mut c_void);
}

pub(crate) fn probe_support() -> VirtualDisplaySupport {
    // SAFETY: 只读查询 Objective-C 运行时中 `CGVirtualDisplay*` 类是否存在。
    let avail = unsafe { together_vd_probe() != 0 };
    VirtualDisplaySupport {
        supported: avail,
        backend: VirtualDisplayBackendKind::CoreGraphicsVirtualDisplay,
        driver_installed: avail,
        detail: if avail {
            "macOS CGVirtualDisplay runtime available".into()
        } else {
            "CGVirtualDisplay runtime classes unavailable on this macOS version".into()
        },
    }
}

pub(crate) struct PlatformHandle {
    ptr: NonNull<c_void>,
}

// SAFETY: `TogetherVirtualDisplayHandle` 在创建后仅在 `Drop` 时销毁一次，不共享可变状态。
unsafe impl Send for PlatformHandle {}
// SAFETY: 同上；结构体对外只暴露不可变查询与消费销毁。
unsafe impl Sync for PlatformHandle {}

impl PlatformHandle {
    pub(crate) fn create(
        id: u32,
        spec: &VirtualDisplaySpec,
    ) -> Result<(Self, VirtualDisplayInfo), VirtualDisplayError> {
        let cname =
            CString::new(spec.name.as_str()).map_err(|_| VirtualDisplayError::InvalidSpec("interior nul".into()))?;
        let serial = NEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
        let mut display_id = 0u32;
        let mut out_code = 0i32;
        let mut err_buf = [0 as c_char; 256];
        // SAFETY: 各输入输出指针均指向本栈有效变量或空指针；成功返回后所有权移交 `PlatformHandle`。
        let ptr = unsafe {
            together_vd_create(
                cname.as_ptr(),
                spec.width,
                spec.height,
                spec.refresh_hz,
                i32::from(spec.hidpi),
                serial,
                &mut display_id,
                &mut out_code,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        let Some(ptr) = NonNull::new(ptr) else {
            // SAFETY: 原生层已以 NUL 结尾写入错误描述。
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(match out_code {
                1 => VirtualDisplayError::Unsupported,
                2 => VirtualDisplayError::PermissionOrEntitlement(msg),
                _ => VirtualDisplayError::Os(msg),
            });
        };
        Ok((
            Self { ptr },
            VirtualDisplayInfo {
                id,
                display_id,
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
        // SAFETY: `self.ptr` 由 `together_vd_create` 返回且尚未释放，在此配对销毁并触发系统热拔出。
        unsafe { together_vd_destroy(self.ptr.as_ptr()) }
    }
}

impl fmt::Debug for PlatformHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreGraphicsVirtualDisplayHandle")
            .finish_non_exhaustive()
    }
}
