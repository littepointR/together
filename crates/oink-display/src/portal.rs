// SPDX-License-Identifier: GPL-3.0-only

//! Projected viewport portals and coordinate mapping into remote displays.

use oink_foundation::display::DisplayInfo;
use oink_foundation::{DeviceId, Point, Rect};
use serde::{Deserialize, Serialize};

/// A remote screen viewport rendered inside a native Together viewer window.
///
/// The viewer window itself becomes a portal in the local desktop coordinate
/// system: moving the cursor inside `local_viewport` hands pointer and keyboard
/// focus to `target_device` over Oink's single `I0` input channel while
/// mapping viewport positions linearly onto the remote display bounds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectedPortal {
    pub session_id: u32,
    pub target_device: DeviceId,
    pub target_display: Option<String>,
    pub target_display_id: u32,
    /// Effective video viewport in local desktop coordinates (Quartz points /
    /// Win32 pixels, top-left origin), excluding letterbox/pillarbox bars.
    pub local_viewport: Rect,
    pub active: bool,
    pub fullscreen: bool,
}

/// Computes the centered aspect-fitted rectangle for `content_width × content_height`
/// inside `container` (matching `AVLayerVideoGravityResizeAspect`).
pub fn aspect_fit_rect(container: Rect, content_width: f64, content_height: f64) -> Rect {
    if !container.x.is_finite()
        || !container.y.is_finite()
        || !container.w.is_finite()
        || !container.h.is_finite()
        || !content_width.is_finite()
        || !content_height.is_finite()
        || container.w <= 0.0
        || container.h <= 0.0
        || content_width <= 0.0
        || content_height <= 0.0
    {
        return container;
    }

    let scale = f64::min(container.w / content_width, container.h / content_height);
    let fitted_w = content_width * scale;
    let fitted_h = content_height * scale;
    let x = container.x + (container.w - fitted_w) * 0.5;
    let y = container.y + (container.h - fitted_h) * 0.5;
    Rect::new(x, y, fitted_w, fitted_h)
}

/// Clamps `pt` inside the half-open rectangle `[rect.x, rect.right()) × [rect.y, rect.bottom())`
/// so `rect.contains(result)` holds for any positive-sized finite rectangle.
pub fn clamp_half_open(rect: Rect, pt: Point) -> Point {
    const EPS: f64 = 1e-3;
    let max_x = if rect.w > EPS {
        rect.right() - EPS
    } else {
        rect.x
    };
    let max_y = if rect.h > EPS {
        rect.bottom() - EPS
    } else {
        rect.y
    };
    let px = if pt.x.is_finite() { pt.x } else { rect.x };
    let py = if pt.y.is_finite() { pt.y } else { rect.y };
    Point::new(px.clamp(rect.x, max_x), py.clamp(rect.y, max_y))
}

/// Linearly maps a local point inside `viewport` onto `remote_bounds`, clamped
/// within `remote_bounds` (half-open).
pub fn map_viewport_to_remote(local_pt: Point, viewport: Rect, remote_bounds: Rect) -> Point {
    if !viewport.w.is_finite() || !viewport.h.is_finite() || viewport.w <= 0.0 || viewport.h <= 0.0 {
        return clamp_half_open(remote_bounds, remote_bounds.center());
    }
    let lx = if local_pt.x.is_finite() {
        local_pt.x
    } else {
        viewport.x + viewport.w * 0.5
    };
    let ly = if local_pt.y.is_finite() {
        local_pt.y
    } else {
        viewport.y + viewport.h * 0.5
    };
    let u = ((lx - viewport.x) / viewport.w).clamp(0.0, 1.0);
    let v = ((ly - viewport.y) / viewport.h).clamp(0.0, 1.0);
    let rx = remote_bounds.x + u * remote_bounds.w;
    let ry = remote_bounds.y + v * remote_bounds.h;
    clamp_half_open(remote_bounds, Point::new(rx, ry))
}

/// Inverse mapping from `remote_bounds` back into `viewport` (half-open).
pub fn map_remote_to_viewport(remote_pt: Point, remote_bounds: Rect, viewport: Rect) -> Point {
    if !remote_bounds.w.is_finite()
        || !remote_bounds.h.is_finite()
        || remote_bounds.w <= 0.0
        || remote_bounds.h <= 0.0
    {
        return clamp_half_open(viewport, viewport.center());
    }
    let rx = if remote_pt.x.is_finite() {
        remote_pt.x
    } else {
        remote_bounds.x + remote_bounds.w * 0.5
    };
    let ry = if remote_pt.y.is_finite() {
        remote_pt.y
    } else {
        remote_bounds.y + remote_bounds.h * 0.5
    };
    let u = ((rx - remote_bounds.x) / remote_bounds.w).clamp(0.0, 1.0);
    let v = ((ry - remote_bounds.y) / remote_bounds.h).clamp(0.0, 1.0);
    let lx = viewport.x + u * viewport.w;
    let ly = viewport.y + v * viewport.h;
    clamp_half_open(viewport, Point::new(lx, ly))
}

/// Resolves the target remote [`DisplayInfo`] matching an optional display key
/// or numeric display identifier.
pub fn resolve_target_display<'a>(
    displays: &'a [DisplayInfo],
    display_key: Option<&str>,
    display_id: u32,
) -> Option<&'a DisplayInfo> {
    if let Some(key) = display_key
        && let Some(found) = displays.iter().find(|d| d.key == key)
    {
        return Some(found);
    }
    if display_id == 0 {
        return displays.iter().find(|d| d.is_primary).or_else(|| displays.first());
    }
    let id_text = display_id.to_string();
    displays
        .iter()
        .find(|d| d.key == id_text)
        .or_else(|| displays.get(display_id as usize))
        .or_else(|| displays.iter().find(|d| d.is_primary))
        .or_else(|| displays.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp(key: &str, primary: bool, bounds: Rect) -> DisplayInfo {
        DisplayInfo {
            key: key.to_owned(),
            name: key.to_owned(),
            bounds,
            pixel_width: bounds.w as u32,
            pixel_height: bounds.h as u32,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: primary,
            is_builtin: false,
            is_virtual: false,
        }
    }

    #[test]
    fn aspect_fit_letterboxes_16_9_inside_16_10() {
        // Container: 1600x1000 (16:10), content: 1920x1080 (16:9).
        // Width matches 1600; height becomes 900 centered vertically at y = 50.
        let fit = aspect_fit_rect(Rect::new(100.0, 200.0, 1600.0, 1000.0), 1920.0, 1080.0);
        assert!((fit.x - 100.0).abs() < 1e-9);
        assert!((fit.y - 250.0).abs() < 1e-9);
        assert!((fit.w - 1600.0).abs() < 1e-9);
        assert!((fit.h - 900.0).abs() < 1e-9);
    }

    #[test]
    fn aspect_fit_pillarboxes_4_3_inside_16_9() {
        // Container: 1600x900 (16:9), content: 1200x900 (4:3).
        // Height matches 900; width becomes 1200 centered horizontally at x = 200.
        let fit = aspect_fit_rect(Rect::new(0.0, 0.0, 1600.0, 900.0), 1200.0, 900.0);
        assert!((fit.x - 200.0).abs() < 1e-9);
        assert!((fit.y - 0.0).abs() < 1e-9);
        assert!((fit.w - 1200.0).abs() < 1e-9);
        assert!((fit.h - 900.0).abs() < 1e-9);
    }

    #[test]
    fn half_open_corners_and_roundtrip_mapping() {
        let vp = Rect::new(200.0, 150.0, 800.0, 450.0);
        let remote = Rect::new(-1920.0, 0.0, 1920.0, 1080.0);

        // Top-left maps to exact remote origin.
        let tl = map_viewport_to_remote(Point::new(200.0, 150.0), vp, remote);
        assert!((tl.x - (-1920.0)).abs() < 1e-9);
        assert!((tl.y - 0.0).abs() < 1e-9);
        assert!(remote.contains(tl));

        // Center maps to exact remote center.
        let center = map_viewport_to_remote(Point::new(600.0, 375.0), vp, remote);
        assert!((center.x - (-960.0)).abs() < 1e-9);
        assert!((center.y - 540.0).abs() < 1e-9);

        // Bottom-right clamps strictly inside half-open remote bounds.
        let br = map_viewport_to_remote(Point::new(1000.0, 600.0), vp, remote);
        assert!(remote.contains(br));
        assert!(br.x < remote.right() && br.x >= remote.right() - 0.01);
        assert!(br.y < remote.bottom() && br.y >= remote.bottom() - 0.01);

        // Bottom-left and top-right also contained.
        assert!(remote.contains(map_viewport_to_remote(Point::new(200.0, 600.0), vp, remote)));
        assert!(remote.contains(map_viewport_to_remote(Point::new(1000.0, 150.0), vp, remote)));

        // Roundtrip at interior point.
        let sample = Point::new(420.0, 310.0);
        let r = map_viewport_to_remote(sample, vp, remote);
        let back = map_remote_to_viewport(r, remote, vp);
        assert!((back.x - sample.x).abs() < 1e-6);
        assert!((back.y - sample.y).abs() < 1e-6);
        assert!(vp.contains(back));
    }

    #[test]
    fn resolve_target_display_matches_key_id_or_primary() {
        let displays = vec![
            disp("secondary", false, Rect::new(1920.0, 0.0, 1280.0, 720.0)),
            disp("primary", true, Rect::new(0.0, 0.0, 1920.0, 1080.0)),
            disp("2", false, Rect::new(3200.0, 0.0, 800.0, 600.0)),
        ];

        assert_eq!(
            resolve_target_display(&displays, Some("secondary"), 0)
                .unwrap()
                .key,
            "secondary"
        );
        assert_eq!(
            resolve_target_display(&displays, None, 0).unwrap().key,
            "primary"
        );
        assert_eq!(
            resolve_target_display(&displays, None, 2).unwrap().key,
            "2"
        );
        // Unknown key / display_id falls back cleanly to primary.
        assert_eq!(
            resolve_target_display(&displays, Some("missing"), 99)
                .unwrap()
                .key,
            "primary"
        );
        assert!(resolve_target_display(&[], None, 0).is_none());
    }
}
