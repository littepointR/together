// SPDX-License-Identifier: GPL-3.0-only

//! macOS 顶层非激活任务切换器 HUD（基于 `NSPanel` 与 `CALayer`，支持原生全屏 Space 上方显示）。

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSPanel, NSPopUpMenuWindowLevel, NSScreen, NSView,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFData, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};

use super::Frame;
use crate::diagnostics::{Event as DiagnosticEvent, Health};

define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "TogetherTaskSwitcherPanel"]
    struct SwitcherPanel;
    impl SwitcherPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { false }
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { false }
    }
    unsafe impl NSObjectProtocol for SwitcherPanel {}
);

struct Window {
    panel: Retained<SwitcherPanel>,
    layer: Retained<CALayer>,
}

struct Ui {
    owner: u64,
    desired: usize,
    generation: u64,
    windows: Vec<Window>,
}

thread_local! { static UI: RefCell<Option<Ui>> = const { RefCell::new(None) }; }
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Update {
    frames: Vec<Frame>,
}

pub(super) struct Backend {
    health: Arc<Health>,
    generation: u64,
    slot: Arc<Mutex<Option<Update>>>,
    posted: Arc<AtomicBool>,
}

impl Backend {
    pub(super) fn new(health: Arc<Health>) -> Option<Self> {
        Some(Self {
            health,
            generation: GENERATION.fetch_add(1, Ordering::AcqRel) + 1,
            slot: Arc::new(Mutex::new(None)),
            posted: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(super) fn present(&mut self, frames: Vec<Frame>) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Update { frames });
        if self.posted.swap(true, Ordering::AcqRel) {
            return;
        }
        let (slot, posted, generation) = (self.slot.clone(), self.posted.clone(), self.generation);
        let health = self.health.clone();
        let ticket = health.ticket();
        on_main(move || {
            ticket.start();
            posted.store(false, Ordering::Release);
            let Some(mtm) = MainThreadMarker::new() else { return };
            if GENERATION.load(Ordering::Acquire) != generation {
                health.event(DiagnosticEvent::StaleGeneration, generation);
                return;
            }
            let update = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if update.is_none() {
                health.event(DiagnosticEvent::EmptyWake, 0);
            }
            let update = update.unwrap_or_default();
            apply(mtm, generation, health.id, update.frames);
            health.applied();
        });
    }

    pub(super) fn hide(&mut self) {
        self.present(Vec::new());
    }

    pub(super) fn pump(&mut self) {}
}

fn make_window(mtm: MainThreadMarker) -> Window {
    // SAFETY: Nonactivating `NSPanel` subclass initializer called on the main thread.
    let panel: Retained<SwitcherPanel> = unsafe {
        msg_send![SwitcherPanel::alloc(mtm),
        initWithContentRect: NSRect::new(NSPoint::ZERO, NSSize::new(1.0, 1.0)),
        styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        backing: NSBackingStoreType::Buffered, defer: false]
    };
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    let policy = oink_foundation::panel_policy::PanelPolicy::BACKEND_OVERLAY;
    panel.setHidesOnDeactivate(policy.hides_on_deactivate);
    panel.setCanHide(policy.can_hide);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    // SAFETY: Retained by `UI` until `orderOut` + `close`.
    unsafe { panel.setReleasedWhenClosed(false) };
    let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, NSSize::new(1.0, 1.0)));
    let layer = CALayer::new();
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    panel.setContentView(Some(&view));
    Window { panel, layer }
}

fn apply(mtm: MainThreadMarker, generation: u64, owner: u64, frames: Vec<Frame>) {
    let _ = NSApplication::sharedApplication(mtm);
    let primary_h = NSScreen::screens(mtm)
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height);
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        if ui.as_ref().is_none_or(|u| u.generation != generation) {
            if let Some(old) = ui.take() {
                for w in old.windows {
                    w.panel.orderOut(None);
                    w.panel.close();
                }
            }
            *ui = Some(Ui {
                owner,
                desired: 0,
                generation,
                windows: Vec::new(),
            });
        }
        let ui = ui.as_mut().expect("initialized");
        ui.desired = frames.len();
        while ui.windows.len() > frames.len() {
            let w = ui.windows.pop().expect("nonempty");
            w.panel.orderOut(None);
            w.panel.close();
        }
        while ui.windows.len() < frames.len() {
            ui.windows.push(make_window(mtm));
        }
        // SAFETY: Process-lifetime immutable CoreGraphics color-space constant.
        let Some(space) = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })) else {
            return;
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for (w, f) in ui.windows.iter_mut().zip(frames) {
            let b = f.bounds;
            w.panel.setFrame_display(
                NSRect::new(NSPoint::new(b.x, primary_h - b.bottom()), NSSize::new(b.w, b.h)),
                false,
            );
            // SAFETY: `f.pixels` is a contiguous initialized premultiplied BGRA u32 buffer.
            let bytes = unsafe { std::slice::from_raw_parts(f.pixels.as_ptr().cast::<u8>(), f.pixels.len() * 4) };
            let data = CFData::from_bytes(bytes);
            let Some(provider) = CGDataProvider::with_cf_data(Some(&data)) else {
                continue;
            };
            // SAFETY: Width/height/stride match the owned BGRA byte provider.
            let image = unsafe {
                CGImage::new(
                    f.width,
                    f.height,
                    8,
                    32,
                    f.width * 4,
                    Some(&space),
                    CGBitmapInfo(CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0),
                    Some(&provider),
                    std::ptr::null(),
                    false,
                    CGColorRenderingIntent::RenderingIntentDefault,
                )
            };
            let Some(image) = image else { continue };
            // SAFETY: CoreGraphics image is a valid CALayer content object.
            unsafe {
                w.layer.setContents(Some(
                    &*(image.as_ref() as *const CGImage).cast::<objc2::runtime::AnyObject>(),
                ))
            };
            w.layer
                .setFrame(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(b.w, b.h)));
            w.panel.orderFrontRegardless();
        }
        CATransaction::commit();
    });
}

#[repr(C)]
struct DispatchQueue {
    _private: [u8; 0],
}

unsafe extern "C" {
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(queue: *const DispatchQueue, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

type Job = Box<dyn FnOnce() + Send + 'static>;

extern "C" fn trampoline(context: *mut c_void) {
    // SAFETY: `on_main` transfers the boxed closure once to the main dispatch queue.
    let job = unsafe { Box::from_raw(context.cast::<Job>()) };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
        tracing::error!("task switcher main-thread operation panicked");
    }
}

fn on_main(f: impl FnOnce() + Send + 'static) {
    let job: Box<Job> = Box::new(Box::new(f));
    // SAFETY: Process-lifetime main queue; trampoline consumes the Box once.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(job).cast(), trampoline) };
}

pub(crate) fn diagnose(health: &Health, mtm: MainThreadMarker) {
    UI.with(|slot| {
        let ui = slot.borrow();
        let panels: Vec<_> = ui
            .as_ref()
            .into_iter()
            .flat_map(|u| {
                u.windows
                    .iter()
                    .enumerate()
                    .map(|(i, w)| (&*w.panel as &NSPanel, i < u.desired, !w.layer.isHidden()))
            })
            .collect();
        crate::diagnostics::macos::visibility(
            health,
            ui.as_ref().map_or(0, |u| u.owner),
            ui.as_ref().map_or(0, |u| u.generation),
            panels,
            mtm,
        );
    });
}

pub(super) fn annotation_unit(_screen: oink_foundation::Rect) -> f64 {
    1.0
}
