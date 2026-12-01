// SPDX-License-Identifier: GPL-3.0-only

//! Projected-screen viewport portals: routes local cursor/keyboard inside an
//! active remote viewer window over Oink's single `I0` stream.

use super::*;
use oink_display::portal::{
    ProjectedPortal, clamp_half_open, map_remote_to_viewport, map_viewport_to_remote, resolve_target_display,
};

#[derive(Clone, Debug)]
pub(super) struct PortalCursor {
    pub session_id: u32,
    pub target: ScreenId,
    pub viewport_pos: Point,
    pub viewport_rect: Rect,
}

impl Router {
    /// Replaces the active list of projected viewer portals reported by the native
    /// render subsystem.
    pub fn set_projected_portals(&mut self, portals: Vec<ProjectedPortal>) {
        let old_active: HashSet<u32> = self
            .projected_portals
            .iter()
            .filter(|p| p.active)
            .map(|p| p.session_id)
            .collect();
        self.projected_portals = portals;

        for portal in &self.projected_portals {
            if portal.active
                && !old_active.contains(&portal.session_id)
                && self.portal_escaped_session == Some(portal.session_id)
            {
                self.portal_escaped_session = None;
            }
        }
        if let Some(escaped) = self.portal_escaped_session
            && !self.projected_portals.iter().any(|p| p.session_id == escaped)
        {
            self.portal_escaped_session = None;
        }

        if let Some(mut pc) = self.portal_cursor.take() {
            if self.holder != pc.target.device {
                // Focus already moved elsewhere via another path.
            } else if let Some(portal) = self
                .projected_portals
                .iter()
                .find(|p| {
                    p.session_id == pc.session_id
                        && p.active
                        && p.target_device == pc.target.device
                        && p.local_viewport.w > 0.0
                        && p.local_viewport.h > 0.0
                        && self.input_ready(p.target_device)
                })
                .cloned()
            {
                let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
                let norm = map_viewport_to_remote(pc.viewport_pos, pc.viewport_rect, unit);
                pc.viewport_pos = map_remote_to_viewport(norm, unit, portal.local_viewport);
                pc.viewport_rect = portal.local_viewport;
                self.portal_cursor = Some(pc);
            } else {
                let exit_pos = self
                    .locate(pc.viewport_pos)
                    .map(|(k, b)| ScreenPos::new(ScreenId::new(self.me(), k), b.clamp(pc.viewport_pos)))
                    .or_else(|| self.exit_point.clone());
                self.reclaim_focus(exit_pos);
            }
        }

        if self.portal_cursor.is_none() && self.holder == self.me() && self.can_enter_projected_portal() {
            let candidates = self.projected_portals.clone();
            for portal in candidates.into_iter().rev() {
                if !portal.active
                    || old_active.contains(&portal.session_id)
                    || portal.target_device == self.me()
                    || portal.local_viewport.w <= 0.0
                    || portal.local_viewport.h <= 0.0
                    || self.portal_escaped_session == Some(portal.session_id)
                    || !self.input_ready(portal.target_device)
                {
                    continue;
                }
                let pointer_inside = self
                    .pointer
                    .as_ref()
                    .is_some_and(|p| portal.local_viewport.contains(p.local));
                if portal.fullscreen || pointer_inside {
                    let entry_pt = self
                        .pointer
                        .as_ref()
                        .filter(|p| portal.local_viewport.contains(p.local))
                        .map(|p| p.local)
                        .unwrap_or_else(|| portal.local_viewport.center());
                    if self.enter_projected_portal(&portal, entry_pt) {
                        break;
                    }
                }
            }
        }
    }

    pub fn projected_portals(&self) -> &[ProjectedPortal] {
        &self.projected_portals
    }

    pub fn active_projected_portal(&self) -> Option<u32> {
        self.portal_cursor
            .as_ref()
            .filter(|pc| self.holder == pc.target.device)
            .map(|pc| pc.session_id)
    }

    /// Directly focuses and routes input into a projected session (used by the Task Switcher).
    pub fn activate_projected_portal(&mut self, session_id: u32) -> Result<(), FocusLockError> {
        if self.paused || self.fully_paused {
            return Err(FocusLockError::Paused);
        }
        if !self.capture_available || self.mouse_local() {
            return Err(FocusLockError::Unavailable);
        }
        let Some(index) = self.projected_portals.iter().position(|p| {
            p.session_id == session_id
                && p.target_device != self.me()
                && p.local_viewport.w > 0.0
                && p.local_viewport.h > 0.0
                && self.input_ready(p.target_device)
        }) else {
            return Err(FocusLockError::Unavailable);
        };
        // Native focus events may arrive slightly after the switcher commits; mark
        // the target portal optimistically active so input does not bounce away.
        self.projected_portals[index].active = true;
        let portal = self.projected_portals[index].clone();
        self.portal_escaped_session = None;
        if self.active_projected_portal() == Some(session_id) {
            return Ok(());
        }
        let entry_pt = if self.holder == self.me() {
            self.pointer
                .as_ref()
                .filter(|p| portal.local_viewport.contains(p.local))
                .map(|p| p.local)
                .unwrap_or_else(|| portal.local_viewport.center())
        } else {
            let center = portal.local_viewport.center();
            let local_pos = self
                .locate(center)
                .map(|(k, b)| ScreenPos::new(ScreenId::new(self.me(), k), b.clamp(center)))
                .or_else(|| self.primary_display_center());
            self.reclaim_focus(local_pos);
            center
        };
        if self.enter_projected_portal(&portal, entry_pt) {
            Ok(())
        } else {
            Err(FocusLockError::Unavailable)
        }
    }

    fn can_enter_projected_portal(&self) -> bool {
        !self.paused
            && !self.fully_paused
            && self.capture_available
            && !self.mouse_local()
            && !self.leave_blocked()
            && !self.local_lock_escape_held()
    }

    fn remote_display_info(&self, portal: &ProjectedPortal) -> Option<DisplayInfo> {
        let peer = self.peers.get(&portal.target_device)?;
        resolve_target_display(
            &peer.displays,
            portal.target_display.as_deref(),
            portal.target_display_id,
        )
        .cloned()
    }

    fn enter_projected_portal(&mut self, portal: &ProjectedPortal, local_pt: Point) -> bool {
        if portal.target_device == self.me()
            || !portal.active
            || portal.local_viewport.w <= 0.0
            || portal.local_viewport.h <= 0.0
            || !self.input_ready(portal.target_device)
        {
            return false;
        }
        let Some(remote_display) = self.remote_display_info(portal) else {
            return false;
        };
        let clamped_local = clamp_half_open(portal.local_viewport, local_pt);
        let remote_pos = map_viewport_to_remote(clamped_local, portal.local_viewport, remote_display.bounds);
        let target_screen = ScreenId::new(portal.target_device, remote_display.key.clone());
        let dst = ScreenPos::new(target_screen.clone(), remote_pos);
        let use_shortcut = self.pointer_move_hidden(portal.target_device) && self.pointer_move_hidden(self.holder);

        self.dnd_abort("pointer entered projected portal");
        self.hand_off_with_entry(dst, None, use_shortcut);
        if self.holder == portal.target_device {
            self.portal_cursor = Some(PortalCursor {
                session_id: portal.session_id,
                target: target_screen,
                viewport_pos: clamped_local,
                viewport_rect: portal.local_viewport,
            });
            return true;
        }
        false
    }

    pub(super) fn projected_portal_local_entry(&mut self, cur: &ScreenPos) -> Option<Disposition> {
        if self.holder != self.me() || !self.can_enter_projected_portal() {
            return None;
        }
        if let Some(escaped) = self.portal_escaped_session {
            let still_inside_escaped = self.projected_portals.iter().any(|p| {
                p.session_id == escaped
                    && p.active
                    && p.local_viewport.w > 0.0
                    && p.local_viewport.h > 0.0
                    && p.local_viewport.contains(cur.local)
            });
            if !still_inside_escaped {
                self.portal_escaped_session = None;
            }
        }
        let portal = self
            .projected_portals
            .iter()
            .rev()
            .find(|p| {
                p.active
                    && p.target_device != self.me()
                    && p.local_viewport.w > 0.0
                    && p.local_viewport.h > 0.0
                    && p.local_viewport.contains(cur.local)
                    && self.portal_escaped_session != Some(p.session_id)
                    && self.input_ready(p.target_device)
            })
            .cloned()?;
        if self.enter_projected_portal(&portal, cur.local) {
            Some(Disposition::Swallow)
        } else {
            None
        }
    }

    pub(super) fn projected_portal_click_entry(&mut self, cursor: Option<Point>) {
        if self.holder != self.me() || !self.can_enter_projected_portal() {
            return;
        }
        let Some(at) = cursor.or_else(|| self.pointer.as_ref().map(|p| p.local)) else {
            return;
        };
        let Some(portal) = self
            .projected_portals
            .iter()
            .rev()
            .find(|p| {
                p.active
                    && p.target_device != self.me()
                    && p.local_viewport.w > 0.0
                    && p.local_viewport.h > 0.0
                    && p.local_viewport.contains(at)
                    && self.input_ready(p.target_device)
            })
            .cloned()
        else {
            return;
        };
        self.portal_escaped_session = None;
        self.enter_projected_portal(&portal, at);
    }

    pub(super) fn projected_portal_motion(&mut self, dx: f64, dy: f64) -> Option<Disposition> {
        let mut pc = self.portal_cursor.clone()?;
        if self.holder != pc.target.device {
            self.portal_cursor = None;
            return None;
        }
        let Some(portal) = self
            .projected_portals
            .iter()
            .find(|p| p.session_id == pc.session_id && p.active && p.target_device == pc.target.device)
            .cloned()
        else {
            self.portal_cursor = None;
            self.reclaim_focus(self.exit_point.clone());
            return Some(Disposition::Swallow);
        };
        if !dx.is_finite() || !dy.is_finite() {
            return Some(Disposition::Swallow);
        }

        let raw_next = Point::new(pc.viewport_pos.x + dx, pc.viewport_pos.y + dy);
        let remote_button_held = self.cfg.settings.button_handoff == ButtonHandoff::Block
            && (!self.buttons.is_empty() || !self.button_refs.is_empty());
        let confined = portal.fullscreen || self.locked() || self.game_mode().active || remote_button_held;
        let can_exit = !confined || self.pointer_lock_escape_held();

        if !portal.local_viewport.contains(raw_next) {
            if can_exit {
                if portal.fullscreen || self.locked() {
                    self.portal_escaped_session = Some(pc.session_id);
                }
                self.portal_cursor = None;
                if self.locked() {
                    if self.locked_device() == Some(pc.target.device) {
                        self.set_locked(false);
                    }
                    self.suspend_focus_lock();
                }
                let exit_pos = self
                    .locate(raw_next)
                    .map(|(k, b)| ScreenPos::new(ScreenId::new(self.me(), k), b.clamp(raw_next)));
                self.reclaim_focus(exit_pos);
                return Some(Disposition::Swallow);
            }
            let clamped_next = clamp_half_open(portal.local_viewport, raw_next);
            if let Some(remote_display) = self.remote_display_info(&portal) {
                self.send_portal_step(
                    &pc.target,
                    remote_display.bounds,
                    portal.local_viewport,
                    pc.viewport_pos,
                    clamped_next,
                );
            }
            pc.viewport_pos = clamped_next;
            pc.viewport_rect = portal.local_viewport;
            self.portal_cursor = Some(pc);
            return Some(Disposition::Swallow);
        }

        if let Some(remote_display) = self.remote_display_info(&portal) {
            self.send_portal_step(
                &pc.target,
                remote_display.bounds,
                portal.local_viewport,
                pc.viewport_pos,
                raw_next,
            );
        }
        pc.viewport_pos = raw_next;
        pc.viewport_rect = portal.local_viewport;
        self.portal_cursor = Some(pc);
        Some(Disposition::Swallow)
    }

    fn send_portal_step(
        &mut self,
        target: &ScreenId,
        remote_bounds: Rect,
        vp_rect: Rect,
        from_vp: Point,
        to_vp: Point,
    ) {
        let remote_cur = map_viewport_to_remote(from_vp, vp_rect, remote_bounds);
        let remote_next = map_viewport_to_remote(to_vp, vp_rect, remote_bounds);
        let p_cur = ScreenPos::new(target.clone(), remote_cur);
        let p_next = ScreenPos::new(target.clone(), remote_next);
        let (wire_dx, wire_dy) = match (self.layout.to_plane(&p_cur), self.layout.to_plane(&p_next)) {
            (Some(q0), Some(q1)) => {
                let gain = self
                    .layout
                    .gap_topology()
                    .and_then(|t| {
                        t.pointer_gain(
                            &oink_display::layout::ScreenId::new(target.device, target.display.clone()),
                            self.me(),
                        )
                    })
                    .unwrap_or_else(|| self.layout.remote_pointer_gain(target, self.me()))
                    .max(1e-9);
                ((q1.x - q0.x) / gain, (q1.y - q0.y) / gain)
            }
            _ => {
                let s = self
                    .layout
                    .reference_per_native_unit(target)
                    .unwrap_or_else(|| self.reference_per_native_unit());
                ((remote_next.x - remote_cur.x) * s, (remote_next.y - remote_cur.y) * s)
            }
        };
        if wire_dx != 0.0 || wire_dy != 0.0 {
            self.send_motion(wire_dx, wire_dy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_display::layout::{Layout, OwnerLayoutPreferences, ScreenPlacement, SizeSource};
    use std::collections::BTreeMap;

    const A: DeviceId = DeviceId([1; 32]);
    const B: DeviceId = DeviceId([2; 32]);

    fn disp(key: &str, w: f64, h: f64) -> DisplayInfo {
        DisplayInfo {
            key: key.to_owned(),
            name: key.to_owned(),
            bounds: Rect::new(0.0, 0.0, w, h),
            pixel_width: w as u32,
            pixel_height: h as u32,
            reference_extent: Some(oink_foundation::Size::new(w / 686.0, h / 686.0)),
            rotation_deg: 0,
            is_primary: true,
            is_builtin: false,
            is_virtual: false,
        }
    }

    fn make_pair(hidden_remote: bool) -> (Router, Router) {
        let mut layout = crate::SimpleLayout::new();
        layout.add_screen(
            ScreenId::new(A, "local-1"),
            Rect::new(0.0, 0.0, 1600.0, 1000.0),
            Rect::new(0.0, 0.0, 1600.0 / 686.0, 1000.0 / 686.0),
        );
        layout.add_screen(
            ScreenId::new(B, "remote-1"),
            Rect::new(0.0, 0.0, 1600.0, 1000.0),
            Rect::new(3000.0 / 686.0, 0.0, 1600.0 / 686.0, 1000.0 / 686.0),
        );

        let query: Arc<dyn LayoutQuery> = if hidden_remote {
            let l = Layout {
                screens: vec![
                    ScreenPlacement {
                        id: oink_display::layout::ScreenId::new(A, "local-1"),
                        name: "local-1".into(),
                        local: Rect::new(0.0, 0.0, 1600.0, 1000.0),
                        rect: Rect::new(0.0, 0.0, 1600.0 / 686.0, 1000.0 / 686.0),
                        size_source: SizeSource::Reported,
                        primary: true,
                        builtin: false,
                        device_hidden: false,
                        screen_hidden: false,
                        device_visibility_known: false,
                        screen_visibility_known: false,
                    },
                    ScreenPlacement {
                        id: oink_display::layout::ScreenId::new(B, "remote-1"),
                        name: "remote-1".into(),
                        local: Rect::new(0.0, 0.0, 1600.0, 1000.0),
                        rect: Rect::new(3000.0 / 686.0, 0.0, 1600.0 / 686.0, 1000.0 / 686.0),
                        size_source: SizeSource::Reported,
                        primary: true,
                        builtin: false,
                        device_hidden: true,
                        screen_hidden: true,
                        device_visibility_known: true,
                        screen_visibility_known: true,
                    },
                ],
                ..Layout::default()
            };
            let owners = BTreeMap::<DeviceId, OwnerLayoutPreferences>::new();
            Arc::new(crate::TopologyLayout::from_effective(&l.effective(&owners), |_| true))
        } else {
            Arc::new(layout)
        };

        let mut a = Router::new(
            RouterConfig::new(
                oink_foundation::session::Boot {
                    device_id: A,
                    nonce: [1; 16],
                },
                "local",
                Os::MacOS,
            ),
            query.clone(),
        );
        let mut b = Router::new(
            RouterConfig::new(
                oink_foundation::session::Boot {
                    device_id: B,
                    nonce: [2; 16],
                },
                "remote",
                Os::MacOS,
            ),
            query,
        );

        a.set_local_displays(vec![disp("local-1", 1600.0, 1000.0)]);
        b.set_local_displays(vec![disp("remote-1", 1600.0, 1000.0)]);
        a.set_cursor(Point::new(50.0, 50.0));
        b.set_cursor(Point::new(100.0, 100.0));

        a.attach_input(
            oink_foundation::session::Boot {
                device_id: B,
                nonce: b.session,
            },
            b.session,
            true,
            true,
            FeelProfile::default(),
            0,
        );
        b.attach_input(
            oink_foundation::session::Boot {
                device_id: A,
                nonce: a.session,
            },
            a.session,
            true,
            true,
            FeelProfile::default(),
            0,
        );
        a.peers.get_mut(&B).unwrap().focus_ready = true;
        a.peers.get_mut(&B).unwrap().pointer_move_hidden = true;
        b.peers.get_mut(&A).unwrap().focus_ready = true;
        b.peers.get_mut(&A).unwrap().pointer_move_hidden = true;
        a.set_peer_displays(B, vec![disp("remote-1", 1600.0, 1000.0)]);
        b.set_peer_displays(A, vec![disp("local-1", 1600.0, 1000.0)]);

        a.reclaim_focus(Some(ScreenPos::new(
            ScreenId::new(A, "local-1"),
            Point::new(50.0, 50.0),
        )));
        deliver(&mut a, &mut b);
        deliver(&mut b, &mut a);
        a.set_hotkeys(vec![HotkeyBinding {
            action: "lock_escape".into(),
            chord: crate::hotkey::Chord {
                mods: Mods::NONE,
                key: crate::hotkey::single_key(&["Alt"]).unwrap(),
            },
        }]);
        a.drain_outputs();
        b.drain_outputs();
        (a, b)
    }

    fn deliver(from: &mut Router, to: &mut Router) -> Vec<Output> {
        let outputs = from.drain_outputs();
        for out in &outputs {
            if let Output::Send { to: dst, msg, .. } = out
                && *dst == to.me()
            {
                to.input_message(from.me(), msg.clone(), 1);
            }
        }
        outputs
    }

    fn feed_local_motion(r: &mut Router, dx: f64, dy: f64, cursor: Option<Point>) -> Disposition {
        r.on_local_event(
            &CapturedEvent {
                event: InputEvent::PointerDelta { dx, dy },
                source: SourceKind::Mouse,
                physical: true,
                time_us: 100,
                cursor,
            },
            100,
        )
    }

    #[test]
    fn windowed_portal_scales_coordinates_forwards_input_and_exits_cleanly() {
        let (mut a, mut b) = make_pair(false);
        let viewport = Rect::new(200.0, 150.0, 800.0, 500.0); // 2x scaling into 1600x1000
        a.set_projected_portals(vec![ProjectedPortal {
            session_id: 7,
            target_device: B,
            target_display: Some("remote-1".into()),
            target_display_id: 0,
            local_viewport: viewport,
            active: true,
            fullscreen: false,
        }]);
        assert_eq!(a.focus().holder, A);

        // Slide local cursor into center of viewport (600, 400) => remote (800, 500).
        let disp_enter = feed_local_motion(&mut a, 550.0, 350.0, Some(Point::new(600.0, 400.0)));
        assert_eq!(disp_enter, Disposition::Swallow);
        assert_eq!(a.focus().holder, B);
        assert_eq!(a.active_projected_portal(), Some(7));
        let outs_a = deliver(&mut a, &mut b);
        assert!(
            outs_a
                .iter()
                .any(|o| matches!(o, Output::SetMode(CaptureMode::Remote { .. })))
        );
        deliver(&mut b, &mut a);
        assert_eq!(b.focus().holder, B);
        assert!((b.focus().pointer.as_ref().unwrap().local.x - 800.0).abs() < 1e-3);
        assert!((b.focus().pointer.as_ref().unwrap().local.y - 500.0).abs() < 1e-3);

        // Move inside portal (+100, -50) => remote (+200, -100) => (1000, 400).
        assert_eq!(feed_local_motion(&mut a, 100.0, -50.0, None), Disposition::Swallow);
        deliver(&mut a, &mut b);
        let remote_pt = b.focus().pointer.as_ref().unwrap().local;
        assert!((remote_pt.x - 1000.0).abs() < 1e-3, "got {}", remote_pt.x);
        assert!((remote_pt.y - 400.0).abs() < 1e-3, "got {}", remote_pt.y);

        // Key press/release swallowed locally and injected remotely over I0.
        let kd = a.on_local_event(
            &CapturedEvent {
                event: InputEvent::Key {
                    code: KeyCode::keyboard(0x04),
                    pressed: true,
                },
                source: SourceKind::Keyboard,
                physical: true,
                time_us: 120,
                cursor: None,
            },
            120,
        );
        assert_eq!(kd, Disposition::Swallow);
        let outs_b = {
            deliver(&mut a, &mut b);
            b.drain_outputs()
        };
        assert!(outs_b.iter().any(|o| matches!(
            o,
            Output::Inject(InjectEvent::Key {
                code,
                pressed: true
            }) if *code == KeyCode::keyboard(0x04)
        )));

        // Slide past left edge of portal (from 700 - 600 = 100 < 200) -> exits cleanly back to A.
        assert_eq!(feed_local_motion(&mut a, -600.0, 0.0, None), Disposition::Swallow);
        assert_eq!(a.focus().holder, A);
        assert_eq!(a.active_projected_portal(), None);
        let outs_exit = deliver(&mut a, &mut b);
        assert!(
            outs_exit
                .iter()
                .any(|o| matches!(o, Output::RestoreLocal { at } if (at.x - 100.0).abs() < 1e-6))
        );
    }

    #[test]
    fn held_button_confines_cursor_inside_windowed_portal() {
        let (mut a, mut b) = make_pair(false);
        a.set_projected_portals(vec![ProjectedPortal {
            session_id: 9,
            target_device: B,
            target_display: None,
            target_display_id: 0,
            local_viewport: Rect::new(200.0, 150.0, 800.0, 500.0),
            active: true,
            fullscreen: false,
        }]);
        feed_local_motion(&mut a, 550.0, 350.0, Some(Point::new(600.0, 400.0)));
        deliver(&mut a, &mut b);
        deliver(&mut b, &mut a);

        // Press left mouse button inside portal.
        let down = a.on_local_event(
            &CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: true,
                },
                source: SourceKind::Mouse,
                physical: true,
                time_us: 130,
                cursor: Some(Point::new(600.0, 400.0)),
            },
            130,
        );
        assert_eq!(down, Disposition::Swallow);

        // Moving past border while button is held clamps inside portal instead of exiting.
        feed_local_motion(&mut a, -900.0, 0.0, None);
        assert_eq!(a.focus().holder, B);
        assert_eq!(a.active_projected_portal(), Some(9));

        // Release button, then moving left exits portal.
        a.on_local_event(
            &CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: false,
                },
                source: SourceKind::Mouse,
                physical: true,
                time_us: 140,
                cursor: None,
            },
            140,
        );
        feed_local_motion(&mut a, -50.0, 0.0, None);
        assert_eq!(a.focus().holder, A);
        assert_eq!(a.active_projected_portal(), None);
    }

    #[test]
    fn fullscreen_portal_confines_until_escape_and_reenters_on_click() {
        let (mut a, mut b) = make_pair(false);
        a.set_projected_portals(vec![ProjectedPortal {
            session_id: 11,
            target_device: B,
            target_display: None,
            target_display_id: 0,
            local_viewport: Rect::new(0.0, 0.0, 1600.0, 1000.0),
            active: true,
            fullscreen: true,
        }]);
        assert_eq!(a.focus().holder, B);
        assert_eq!(a.active_projected_portal(), Some(11));
        deliver(&mut a, &mut b);
        deliver(&mut b, &mut a);

        // Moving past edge without escape key stays confined on B.
        feed_local_motion(&mut a, -2000.0, 0.0, None);
        assert_eq!(a.focus().holder, B);

        // Hold Alt (`lock_escape`) and push past left edge -> exits cleanly to A.
        a.on_local_event(
            &CapturedEvent {
                event: InputEvent::Key {
                    code: KeyCode::LEFT_ALT,
                    pressed: true,
                },
                source: SourceKind::Keyboard,
                physical: true,
                time_us: 150,
                cursor: None,
            },
            150,
        );
        feed_local_motion(&mut a, -10.0, 0.0, None);
        assert_eq!(a.focus().holder, A);
        assert_eq!(a.active_projected_portal(), None);

        // Releasing Alt and moving inside fullscreen viewport does not immediately yank focus back.
        a.on_local_event(
            &CapturedEvent {
                event: InputEvent::Key {
                    code: KeyCode::LEFT_ALT,
                    pressed: false,
                },
                source: SourceKind::Keyboard,
                physical: true,
                time_us: 160,
                cursor: None,
            },
            160,
        );
        feed_local_motion(&mut a, 50.0, 50.0, Some(Point::new(50.0, 50.0)));
        assert_eq!(a.focus().holder, A);

        // Clicking inside viewport re-enters the fullscreen portal and forwards the click.
        let click = a.on_local_event(
            &CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: true,
                },
                source: SourceKind::Mouse,
                physical: true,
                time_us: 170,
                cursor: Some(Point::new(400.0, 250.0)),
            },
            170,
        );
        assert_eq!(click, Disposition::Swallow);
        assert_eq!(a.focus().holder, B);
        assert_eq!(a.active_projected_portal(), Some(11));
    }

    #[test]
    fn portal_deactivation_and_hidden_remote_screen_work_cleanly() {
        let (mut a, mut b) = make_pair(true);
        assert!(!a.layout.source_requires_target(B));
        assert!(a.hidden_device(B));

        a.set_projected_portals(vec![ProjectedPortal {
            session_id: 21,
            target_device: B,
            target_display: Some("remote-1".into()),
            target_display_id: 0,
            local_viewport: Rect::new(100.0, 100.0, 800.0, 500.0),
            active: true,
            fullscreen: false,
        }]);
        feed_local_motion(&mut a, 200.0, 200.0, Some(Point::new(300.0, 300.0)));
        assert_eq!(a.focus().holder, B);
        deliver(&mut a, &mut b);
        deliver(&mut b, &mut a);
        assert_eq!(b.focus().holder, B);

        // Deactivating the window reclaims focus back to A immediately.
        a.set_projected_portals(vec![ProjectedPortal {
            session_id: 21,
            target_device: B,
            target_display: Some("remote-1".into()),
            target_display_id: 0,
            local_viewport: Rect::new(100.0, 100.0, 800.0, 500.0),
            active: false,
            fullscreen: false,
        }]);
        assert_eq!(a.focus().holder, A);
        assert_eq!(a.active_projected_portal(), None);
    }
}
