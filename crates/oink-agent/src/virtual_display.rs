// SPDX-License-Identifier: GPL-3.0-only

//! 代理虚拟显示器协调器：管理无头/合盖节点的 `together-virtual-display` 实例并同步 `AgentApi` 状态。

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};
use together_virtual_display::{
    VirtualDisplay, VirtualDisplayBackendKind, VirtualDisplayError, VirtualDisplayInfo, VirtualDisplaySpec,
    VirtualDisplaySupport,
};

use crate::api::{ApiError, ApiEvent, ApiResult};
use crate::node::{Node, lock};

/// 创建虚拟显示器的请求参数。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVirtualDisplayParams {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub refresh_hz: Option<u32>,
    #[serde(default)]
    pub hidpi: Option<bool>,
}

/// 当前节点的虚拟显示器运行时快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplayStatus {
    pub support: VirtualDisplaySupport,
    pub displays: Vec<VirtualDisplayInfo>,
}

enum ManagedEntry {
    Native {
        id: u32,
        handle: VirtualDisplay,
    },
    Simulated(VirtualDisplayInfo),
}

impl ManagedEntry {
    fn id(&self) -> u32 {
        match self {
            Self::Native { id, .. } => *id,
            Self::Simulated(info) => info.id,
        }
    }

    fn info(&self) -> VirtualDisplayInfo {
        match self {
            Self::Native { handle, .. } => handle.info().clone(),
            Self::Simulated(info) => info.clone(),
        }
    }
}

/// 挂在 `node::Inner` 上的虚拟显示器状态表。
#[derive(Default)]
pub(crate) struct State {
    entries: Mutex<Vec<ManagedEntry>>,
    next_id: AtomicU32,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualDisplayState").finish_non_exhaustive()
    }
}

impl State {
    pub(crate) fn shutdown(&self) {
        lock(&self.entries).clear();
    }
}

fn current_support(native_surfaces: bool) -> VirtualDisplaySupport {
    if !native_surfaces {
        return VirtualDisplaySupport {
            supported: true,
            backend: VirtualDisplayBackendKind::Simulated,
            driver_installed: true,
            detail: "headless simulated virtual display runtime".into(),
        };
    }
    together_virtual_display::probe_support()
}

/// 查询当前虚拟显示器支持情况与活跃虚拟显示器列表。
pub(crate) fn status(node: &Node) -> VirtualDisplayStatus {
    let entries = lock(&node.inner.virtual_displays.entries);
    let displays = entries.iter().map(ManagedEntry::info).collect();
    VirtualDisplayStatus {
        support: current_support(node.inner.native_surfaces),
        displays,
    }
}

/// 创建一块高分辨率虚拟显示器并刷新事件。
pub(crate) fn create(node: &Node, params: CreateVirtualDisplayParams) -> ApiResult<VirtualDisplayStatus> {
    let spec = VirtualDisplaySpec {
        name: params.name.unwrap_or_else(|| "Together Virtual".into()),
        width: params.width.unwrap_or(1920),
        height: params.height.unwrap_or(1080),
        refresh_hz: params.refresh_hz.unwrap_or(60),
        hidpi: params.hidpi.unwrap_or(true),
    };
    spec.validate().map_err(|e| ApiError::InvalidArgument {
        message: e.to_string(),
    })?;

    if node.inner.native_surfaces {
        let handle = VirtualDisplay::create(spec).map_err(|e| match e {
            VirtualDisplayError::InvalidSpec(msg) => ApiError::InvalidArgument { message: msg },
            VirtualDisplayError::Unsupported | VirtualDisplayError::DriverNotInstalled => {
                ApiError::Unsupported { message: e.to_string() }
            }
            VirtualDisplayError::PermissionOrEntitlement(msg) | VirtualDisplayError::Os(msg) => {
                ApiError::Unavailable { message: msg }
            }
        })?;
        let id = handle.info().id;
        lock(&node.inner.virtual_displays.entries).push(ManagedEntry::Native { id, handle });
    } else {
        let id = node.inner.virtual_displays.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let info = VirtualDisplayInfo {
            id,
            display_id: 9000 + id,
            name: spec.name,
            width: spec.width,
            height: spec.height,
            refresh_hz: spec.refresh_hz,
            hidpi: spec.hidpi,
        };
        lock(&node.inner.virtual_displays.entries).push(ManagedEntry::Simulated(info));
    }

    let snap = status(node);
    node.emit(ApiEvent::VirtualDisplaysChanged(snap.clone()));
    Ok(snap)
}

/// 移除并热拔出指定 ID 的虚拟显示器。
pub(crate) fn remove(node: &Node, id: u32) -> ApiResult<VirtualDisplayStatus> {
    let removed = {
        let mut entries = lock(&node.inner.virtual_displays.entries);
        let pos = entries
            .iter()
            .position(|e| e.id() == id)
            .ok_or_else(|| ApiError::NotFound {
                message: format!("未找到虚拟显示器 {id}"),
            })?;
        entries.remove(pos)
    };
    drop(removed);
    let snap = status(node);
    node.emit(ApiEvent::VirtualDisplaysChanged(snap.clone()));
    Ok(snap)
}
