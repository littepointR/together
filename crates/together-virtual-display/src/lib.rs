// SPDX-License-Identifier: GPL-3.0-only

//! 无物理显示器（Headless）主机高分辨率虚拟显示器创建与生命周期管理。

use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// 创建虚拟显示器的目标规格参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplaySpec {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub hidpi: bool,
}

impl Default for VirtualDisplaySpec {
    fn default() -> Self {
        Self {
            name: "Together Virtual".into(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            hidpi: true,
        }
    }
}

impl VirtualDisplaySpec {
    /// 校验虚拟显示器宽高（偶数 640..=7680 / 480..=4320）与刷新率（15..=240 Hz）。
    pub fn validate(&self) -> Result<(), VirtualDisplayError> {
        if self.name.trim().is_empty() || self.name.len() > 64 {
            return Err(VirtualDisplayError::InvalidSpec(
                "virtual display name must be 1..=64 bytes".into(),
            ));
        }
        if self.width < 640 || self.width > 7680 || !self.width.is_multiple_of(2) {
            return Err(VirtualDisplayError::InvalidSpec(format!(
                "width {} must be an even value in 640..=7680",
                self.width
            )));
        }
        if self.height < 480 || self.height > 4320 || !self.height.is_multiple_of(2) {
            return Err(VirtualDisplayError::InvalidSpec(format!(
                "height {} must be an even value in 480..=4320",
                self.height
            )));
        }
        if self.refresh_hz < 15 || self.refresh_hz > 240 {
            return Err(VirtualDisplayError::InvalidSpec(format!(
                "refresh_hz {} must be in 15..=240",
                self.refresh_hz
            )));
        }
        Ok(())
    }
}

/// 已创建或模拟的虚拟显示器描述符（可供代理状态广播与前端展示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplayInfo {
    pub id: u32,
    pub display_id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub hidpi: bool,
}

/// 虚拟显示器平台后端类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualDisplayBackendKind {
    CoreGraphicsVirtualDisplay,
    WindowsIddCx,
    Simulated,
}

/// 当前宿主的虚拟显示器支持探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplaySupport {
    pub supported: bool,
    pub backend: VirtualDisplayBackendKind,
    pub driver_installed: bool,
    pub detail: String,
}

/// 虚拟显示器操作错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VirtualDisplayError {
    #[error("invalid virtual display specification: {0}")]
    InvalidSpec(String),
    #[error("virtual display backend is unsupported on this platform")]
    Unsupported,
    #[error("virtual display driver is not installed")]
    DriverNotInstalled,
    #[error("virtual display creation denied by system or entitlements: {0}")]
    PermissionOrEntitlement(String),
    #[error("virtual display OS error: {0}")]
    Os(String),
}

/// 探测当前平台虚拟显示器驱动/运行时是否就绪。
pub fn probe_support() -> VirtualDisplaySupport {
    #[cfg(target_os = "macos")]
    {
        macos::probe_support()
    }
    #[cfg(windows)]
    {
        windows::probe_support()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        VirtualDisplaySupport {
            supported: false,
            backend: VirtualDisplayBackendKind::Simulated,
            driver_installed: false,
            detail: "virtual display is unavailable on this operating system".into(),
        }
    }
}

#[cfg(target_os = "macos")]
type InnerHandle = macos::PlatformHandle;
#[cfg(windows)]
type InnerHandle = windows::PlatformHandle;
#[cfg(not(any(target_os = "macos", windows)))]
#[derive(Debug)]
struct InnerHandle;

/// RAII 虚拟显示器实例：离开作用域或显式销毁时自动从系统拔出。
#[derive(Debug)]
pub struct VirtualDisplay {
    info: VirtualDisplayInfo,
    #[allow(dead_code)]
    inner: InnerHandle,
}

impl VirtualDisplay {
    /// 按指定规格创建并插入一块原生虚拟显示器。
    pub fn create(spec: VirtualDisplaySpec) -> Result<Self, VirtualDisplayError> {
        spec.validate()?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        #[cfg(target_os = "macos")]
        {
            let (inner, info) = macos::PlatformHandle::create(id, &spec)?;
            Ok(Self { info, inner })
        }
        #[cfg(windows)]
        {
            let (inner, info) = windows::PlatformHandle::create(id, &spec)?;
            Ok(Self { info, inner })
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = id;
            Err(VirtualDisplayError::Unsupported)
        }
    }

    /// 返回当前虚拟显示器的元数据（含分配的系统 `display_id`）。
    pub fn info(&self) -> &VirtualDisplayInfo {
        &self.info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_virtual_display_specs_and_probes_without_panicking() {
        assert!(VirtualDisplaySpec::default().validate().is_ok());
        assert!(
            VirtualDisplaySpec {
                name: "".into(),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            VirtualDisplaySpec {
                width: 1921,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            VirtualDisplaySpec {
                width: 320,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            VirtualDisplaySpec {
                refresh_hz: 5,
                ..Default::default()
            }
            .validate()
            .is_err()
        );

        let support = probe_support();
        assert!(!support.detail.is_empty());
    }

    #[test]
    #[ignore = "modifies live host display topology"]
    fn create_and_unplug_live_virtual_display() {
        let vd = VirtualDisplay::create(VirtualDisplaySpec {
            name: "Together Test Headless".into(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            hidpi: true,
        })
        .expect("create live virtual display");
        assert!(vd.info().display_id > 0);
        drop(vd);
    }
}
