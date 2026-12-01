// SPDX-License-Identifier: GPL-3.0-only

//! 跨设备任务切换器原生顶层 HUD 叠加层：在主屏幕（含全屏 Space）上方渲染非激活透明卡片面板。

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use oink_foundation::Rect;

use crate::text;

mod raster;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(target_os = "macos")]
pub(crate) fn diagnose(health: &crate::diagnostics::Health, mtm: objc2::MainThreadMarker) {
    platform::diagnose(health, mtm);
}

/// 已解码为预乘 BGRA (`0xAARRGGBB`) 的设备预览缩略图；`Debug` 仅打印尺寸。
#[derive(Clone, PartialEq, Eq)]
pub struct SwitcherThumbnail {
    pub width: u16,
    pub height: u16,
    pub pixels: Arc<[u32]>,
}

impl std::fmt::Debug for SwitcherThumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SwitcherThumbnail({}x{}, {} px)",
            self.width,
            self.height,
            self.pixels.len()
        )
    }
}

/// 任务切换器中的单台设备卡片模型。
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherCard {
    pub name: String,
    pub mode_badge: String,
    pub active: bool,
    pub thumbnail: Option<SwitcherThumbnail>,
}

/// 一次渲染任务切换器 HUD 的完整视图状态。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwitcherView {
    pub cards: Vec<SwitcherCard>,
    pub selected: usize,
    pub footer_hint: String,
    pub screen: Rect,
    pub pixels_per_unit: f64,
    pub dark: bool,
    pub accent: [u8; 3],
}

#[derive(Debug, Default)]
struct State {
    view: Option<SwitcherView>,
    updated: Option<Instant>,
    stop: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Frame {
    pub bounds: Rect,
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl Frame {
    fn with_alpha(&self, alpha: f64) -> Self {
        if alpha >= 1.0 {
            return self.clone();
        }
        Self {
            bounds: self.bounds,
            width: self.width,
            height: self.height,
            pixels: self
                .pixels
                .iter()
                .map(|p| {
                    [0, 8, 16, 24].into_iter().fold(0, |out, s| {
                        out | (((f64::from((p >> s) & 255) * alpha).round() as u32) << s)
                    })
                })
                .collect(),
        }
    }
}

/// 持久化的后台原生叠加层句柄，可在任意线程更新或隐藏，关闭时由 [`SwitcherOverlay::shutdown`] 销毁窗口。
#[derive(Clone, Debug)]
pub struct SwitcherOverlay {
    health: Arc<crate::diagnostics::Health>,
    shared: Arc<(Mutex<State>, Condvar)>,
}

impl SwitcherOverlay {
    /// 启动任务切换器原生叠加层渲染线程。
    pub fn platform() -> Option<Self> {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let health = crate::diagnostics::Health::new(crate::diagnostics::Kind::Switcher);
        let task_health = health.clone();
        let task = shared.clone();
        std::thread::Builder::new()
            .name("together-task-switcher".into())
            .spawn(move || render_thread(task, task_health))
            .map_err(|_| health.failed())
            .ok()?;
        Some(Self { shared, health })
    }

    /// 更新当前切换器视图；若 `cards` 为空则等效于隐藏。
    pub fn update(&self, view: SwitcherView) {
        self.health.intent(u64::from(!view.cards.is_empty()));
        let (state, cv) = &*self.shared;
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        state.view = Some(view);
        state.updated = Some(Instant::now());
        cv.notify_one();
    }

    /// 隐藏切换器面板。
    pub fn hide(&self) {
        self.update(SwitcherView::default());
    }

    /// 关闭原生窗口与渲染线程。
    pub fn shutdown(&self) {
        let (state, cv) = &*self.shared;
        state.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        cv.notify_one();
    }
}

#[derive(Debug)]
struct Fade {
    from: f64,
    to: f64,
    start: Instant,
}

impl Fade {
    fn new(now: Instant) -> Self {
        Self {
            from: 0.0,
            to: 0.0,
            start: now,
        }
    }

    fn value(&self, now: Instant) -> f64 {
        let duration = if self.to > self.from { 0.08 } else { 0.16 };
        let t = (now.saturating_duration_since(self.start).as_secs_f64() / duration).min(1.0);
        self.from + (self.to - self.from) * (1.0 - (1.0 - t).powi(3))
    }

    fn target(&mut self, shown: bool, now: Instant) {
        let to = f64::from(shown);
        if self.to != to {
            self.from = self.value(now);
            self.to = to;
            self.start = now;
        }
    }
}

fn needs_present(changed: bool, alpha: f64, last_alpha: f64) -> bool {
    changed || (alpha == 0.0 && last_alpha > 0.0) || (alpha - last_alpha).abs() > 0.0001
}

fn render_thread(shared: Arc<(Mutex<State>, Condvar)>, health: Arc<crate::diagnostics::Health>) {
    use crate::diagnostics::Hide;
    let _worker = health.worker();
    health.pulse();
    let Some(mut backend) = platform::Backend::new(health.clone()) else {
        tracing::info!("task switcher native backend unavailable");
        health.failed();
        return;
    };
    let font = text::system_toast();
    let (state, cv) = &*shared;
    let mut fade = Fade::new(Instant::now());
    let mut current_frame: Option<Frame> = None;
    let mut last_view: Option<SwitcherView> = None;
    let mut last_alpha = -1.0;

    loop {
        let (view, expired) = {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            if s.stop {
                health.hide(Hide::Shutdown);
                backend.hide();
                return;
            }
            let expired = s.updated.is_some_and(|t| t.elapsed() >= Duration::from_secs(15));
            if expired {
                s.updated = None;
            }
            (s.view.take(), expired)
        };
        let now = Instant::now();
        if expired {
            fade.target(false, now);
            last_view = None;
            health.hide(Hide::LeaseExpired);
        }
        let mut changed = false;
        if let Some(view) = view
            && last_view.as_ref() != Some(&view)
        {
            let rendered = if view.cards.is_empty() {
                None
            } else {
                raster::raster(&view, &*font)
            };
            if rendered.is_none() {
                health.hide(Hide::Explicit);
            }
            fade.target(rendered.is_some(), now);
            if rendered.is_some() {
                current_frame = rendered;
            }
            last_view = Some(view);
            changed = true;
        }
        let alpha = fade.value(now);
        if needs_present(changed, alpha, last_alpha) {
            let presented = if alpha <= 0.0 {
                vec![]
            } else if let Some(frame) = &current_frame {
                vec![frame.with_alpha(alpha)]
            } else {
                vec![]
            };
            health.frame(presented.len());
            backend.present(presented);
            #[cfg(not(target_os = "macos"))]
            health.applied();
            last_alpha = alpha;
            if alpha <= 0.0 && fade.to == 0.0 {
                current_frame = None;
            }
        }
        if alpha > 0.0 {
            health.pulse();
        }
        backend.pump();
        let s = state.lock().unwrap_or_else(|e| e.into_inner());
        if s.view.is_some() || s.stop {
            continue;
        }
        if alpha > 0.0 || fade.to > 0.0 {
            drop(
                cv.wait_timeout(s, Duration::from_millis(16))
                    .unwrap_or_else(|e| e.into_inner()),
            );
        } else {
            drop(cv.wait(s).unwrap_or_else(|e| e.into_inner()));
        }
    }
}
