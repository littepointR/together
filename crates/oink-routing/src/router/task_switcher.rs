// SPDX-License-Identifier: GPL-3.0-only

//! 任务切换式设备切换器的按键按住循环与提交/取消状态机。

use super::*;
use oink_foundation::input::KeyCode;

/// 路由向 `oink-agent` 发出的任务切换器状态机控制事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskSwitcherEvent {
    /// 打开或移动选中项（`reverse = true` 表示向后切换，例如按住 `Shift`）。
    Step { reverse: bool },
    /// 松开保持修饰键或按下 `Enter`/`Space`，立即跳转到当前选中设备/投射会话。
    Commit,
    /// 按下 `Escape` 或发生安全中断（暂停/切桌面），关闭面板且不改变焦点。
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SwitcherHold {
    pub mods: Mods,
    pub trigger_key: KeyCode,
}

const KEY_ENTER: KeyCode = KeyCode::keyboard(0x28);
const KEY_SPACE: KeyCode = KeyCode::keyboard(0x2C);
const KEY_RIGHT: KeyCode = KeyCode::keyboard(0x4F);
const KEY_LEFT: KeyCode = KeyCode::keyboard(0x50);
const KEY_DOWN: KeyCode = KeyCode::keyboard(0x51);
const KEY_UP: KeyCode = KeyCode::keyboard(0x52);

impl Router {
    /// 识别到 `"task_switcher"` 全局快捷键时启动按住循环状态机（若无修饰键则立即步进并提交）。
    pub(super) fn try_handle_task_switcher_hotkey(&mut self, binding: &HotkeyBinding, reverse: bool) -> bool {
        if binding.action != "task_switcher" {
            return false;
        }
        let code = binding.chord.key;
        self.keys.insert(code, vec![Target::Dropped]);
        self.key_repeats.remove(&code);
        self.start_task_switcher(binding, reverse);
        true
    }

    pub(super) fn start_task_switcher(&mut self, binding: &HotkeyBinding, reverse: bool) {
        self.mask_menu_keys();
        self.out
            .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step {
                reverse,
            })));
        if binding.chord.mods.is_empty() {
            self.switcher_hold = None;
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit)));
        } else {
            self.switcher_hold = Some(SwitcherHold {
                mods: binding.chord.mods,
                trigger_key: binding.chord.key,
            });
        }
    }

    /// 当按住切换器组合键处于活跃状态时，截获 `Tab`/方向键/`Enter`/`Space`/`Escape` 与 `Shift`。
    pub(super) fn task_switcher_active_key(&mut self, code: KeyCode, held: Mods) -> Option<Disposition> {
        let hold = self.switcher_hold?;
        if Mods::of(code) == Some(Mods::SHIFT) && !hold.mods.contains(Mods::SHIFT) {
            // 仅拦截用于反向切换的 Shift，以免多余的 Shift 漏到当前焦点设备；仍保留在 `keys` 中以供 `held` 查询。
            self.keys.insert(code, vec![Target::Dropped]);
            self.key_repeats.remove(&code);
            return Some(Disposition::Swallow);
        }
        if code == hold.trigger_key {
            self.keys.insert(code, vec![Target::Dropped]);
            self.key_repeats.remove(&code);
            self.mask_menu_keys();
            let reverse = held.contains(Mods::SHIFT) && !hold.mods.contains(Mods::SHIFT);
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step {
                    reverse,
                })));
            return Some(Disposition::Swallow);
        }
        if code == KEY_RIGHT || code == KEY_DOWN {
            self.keys.insert(code, vec![Target::Dropped]);
            self.key_repeats.remove(&code);
            self.mask_menu_keys();
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step {
                    reverse: false,
                })));
            return Some(Disposition::Swallow);
        }
        if code == KEY_LEFT || code == KEY_UP {
            self.keys.insert(code, vec![Target::Dropped]);
            self.key_repeats.remove(&code);
            self.mask_menu_keys();
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step {
                    reverse: true,
                })));
            return Some(Disposition::Swallow);
        }
        if code == KeyCode::ESCAPE {
            self.keys.insert(code, vec![Target::Dropped]);
            self.key_repeats.remove(&code);
            self.switcher_hold = None;
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Cancel)));
            return Some(Disposition::Swallow);
        }
        if code == KEY_ENTER || code == KEY_SPACE {
            self.keys.insert(code, vec![Target::Dropped]);
            self.key_repeats.remove(&code);
            self.switcher_hold = None;
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit)));
            return Some(Disposition::Swallow);
        }
        None
    }

    /// 抬起本机物理按键后，若切换器要求的保持修饰键已全部松开，自动提交切换。
    pub(super) fn task_switcher_key_released(&mut self) {
        let Some(hold) = self.switcher_hold else {
            return;
        };
        let still_held = Mods::held(self.keys.keys().copied());
        if (still_held & hold.mods).is_empty() {
            self.switcher_hold = None;
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit)));
        }
    }

    pub(super) fn cancel_task_switcher(&mut self) {
        if self.switcher_hold.take().is_some() {
            self.out
                .push(Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Cancel)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Chord, Os, RouterConfig, SimpleLayout};
    use oink_display::portal::ProjectedPortal;
    use oink_foundation::{display::DisplayInfo, input::InputEvent, session::Boot};

    fn dev(id: u8) -> DeviceId {
        DeviceId([id; 32])
    }

    fn boot(id: u8) -> Boot {
        Boot {
            device_id: dev(id),
            nonce: [id; 16],
        }
    }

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

    fn key_event(code: KeyCode, pressed: bool, ts: Micros) -> CapturedEvent {
        CapturedEvent {
            event: InputEvent::Key { code, pressed },
            source: SourceKind::Keyboard,
            physical: true,
            time_us: ts,
            cursor: None,
        }
    }

    fn deliver(from: &mut Router, peers: &mut [&mut Router]) -> Vec<Output> {
        let outs = from.drain_outputs();
        for out in &outs {
            if let Output::Send { to, msg, .. } = out {
                for p in peers.iter_mut() {
                    if p.me() == *to {
                        p.input_message(from.me(), msg.clone(), 10);
                    }
                }
            }
        }
        outs
    }

    fn make_trio() -> (Router, Router, Router) {
        let a_id = dev(1);
        let b_id = dev(2);
        let c_id = dev(3);
        let mut layout = SimpleLayout::new();
        layout.add_screen(
            ScreenId::new(a_id, "A0"),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(0.0, 0.0, 1920.0 / 686.0, 1080.0 / 686.0),
        );
        layout.add_screen(
            ScreenId::new(b_id, "B0"),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(2000.0 / 686.0, 0.0, 1920.0 / 686.0, 1080.0 / 686.0),
        );
        layout.add_screen(
            ScreenId::new(c_id, "C0"),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(4000.0 / 686.0, 0.0, 1920.0 / 686.0, 1080.0 / 686.0),
        );
        let query: Arc<dyn LayoutQuery> = Arc::new(layout);

        let mut a = Router::new(RouterConfig::new(boot(1), "a", Os::MacOS), query.clone());
        let mut b = Router::new(RouterConfig::new(boot(2), "b", Os::MacOS), query.clone());
        let mut c = Router::new(RouterConfig::new(boot(3), "c", Os::MacOS), query);

        a.set_local_displays(vec![disp("A0", 1920.0, 1080.0)]);
        b.set_local_displays(vec![disp("B0", 1920.0, 1080.0)]);
        c.set_local_displays(vec![disp("C0", 1920.0, 1080.0)]);

        let mut peers = [a, b, c];
        let disps = ["A0", "B0", "C0"];
        for i in 0..3 {
            for j in 0..3 {
                if i == j {
                    continue;
                }
                let rhs_id = peers[j].me();
                let rhs_session = peers[j].session;
                let rhs_boot = boot(rhs_id.0[0]);
                peers[i].attach_input(rhs_boot, rhs_session, true, true, FeelProfile::default(), 0);
                peers[i].peers.get_mut(&rhs_id).unwrap().focus_ready = true;
                peers[i].peers.get_mut(&rhs_id).unwrap().pointer_move_hidden = true;
                peers[i].set_peer_displays(rhs_id, vec![disp(disps[j], 1920.0, 1080.0)]);
            }
        }
        let [mut a, mut b, mut c] = peers;
        a.reclaim_focus(Some(ScreenPos::new(ScreenId::new(a_id, "A0"), Point::new(50.0, 50.0))));
        deliver(&mut a, &mut [&mut b, &mut c]);
        deliver(&mut b, &mut [&mut a, &mut c]);
        deliver(&mut c, &mut [&mut a, &mut b]);
        a.set_hotkeys(vec![HotkeyBinding {
            chord: Chord::parse(&["Ctrl", "Alt", "Tab"]).unwrap(),
            action: "task_switcher".into(),
        }]);
        a.drain_outputs();
        b.drain_outputs();
        c.drain_outputs();
        (a, b, c)
    }

    #[test]
    fn hold_cycle_and_release_commits_without_stuck_keys_when_focus_is_remote() {
        let (mut a, mut b, mut c) = make_trio();
        let b_id = dev(2);
        a.move_pointer_to(b_id).unwrap();
        deliver(&mut a, &mut [&mut b, &mut c]);
        deliver(&mut b, &mut [&mut a, &mut c]);
        assert_eq!(a.focus().holder, b_id);
        let _ = a.drain_outputs();

        let ctrl = KeyCode::LEFT_CTRL;
        let alt = KeyCode::LEFT_ALT;
        let shift = KeyCode::LEFT_SHIFT;
        let tab = KeyCode::keyboard(0x2B);

        // 在焦点位于 B 时按下 Ctrl+Alt+Tab：Ctrl/Alt 已发往 B，Tab 被本机吞掉。
        assert_eq!(a.on_local_event(&key_event(ctrl, true, 1), 1), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(alt, true, 2), 2), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(tab, true, 3), 3), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(tab, false, 4), 4), Disposition::Swallow);

        let outs = a.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step { reverse: false }))
        )));
        assert!(!outs.iter().any(|o| matches!(
            o,
            Output::Send { to, msg: Message::Input(InputMsg::Key { code, .. }), .. }
            if *to == b_id && *code == tab
        )));
        assert!(
            !outs
                .iter()
                .any(|o| matches!(o, Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit))))
        );

        // 按 Shift+Tab 反向步进（Shift 也被吞掉不外泄）。
        assert_eq!(a.on_local_event(&key_event(shift, true, 5), 5), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(tab, true, 6), 6), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(tab, false, 7), 7), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(shift, false, 8), 8), Disposition::Swallow);
        let outs = a.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step { reverse: true }))
        )));

        // 仅松开 Alt 时 Ctrl 仍在按住：不能提前 Commit；Alt 照常在原目标 B 上抬起。
        assert_eq!(a.on_local_event(&key_event(alt, false, 9), 9), Disposition::Swallow);
        let outs = a.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            Output::Send { to, msg: Message::Input(InputMsg::Key { code, pressed: false }), .. }
            if *to == b_id && *code == alt
        )));
        assert!(
            !outs
                .iter()
                .any(|o| matches!(o, Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit))))
        );

        // 最后松开 Ctrl：Ctrl 正常抬起在 B 上，并发出 Commit。
        assert_eq!(a.on_local_event(&key_event(ctrl, false, 10), 10), Disposition::Swallow);
        let outs = a.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            Output::Send { to, msg: Message::Input(InputMsg::Key { code, pressed: false }), .. }
            if *to == b_id && *code == ctrl
        )));
        assert!(
            outs.iter()
                .any(|o| matches!(o, Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit))))
        );
    }

    #[test]
    fn shift_opens_reverse_arrow_steps_and_escape_cancels_cleanly() {
        let (mut a, _b, _c) = make_trio();
        let ctrl = KeyCode::LEFT_CTRL;
        let alt = KeyCode::LEFT_ALT;
        let shift = KeyCode::LEFT_SHIFT;
        let tab = KeyCode::keyboard(0x2B);

        assert_eq!(a.on_local_event(&key_event(ctrl, true, 1), 1), Disposition::Pass);
        assert_eq!(a.on_local_event(&key_event(alt, true, 2), 2), Disposition::Pass);
        assert_eq!(a.on_local_event(&key_event(shift, true, 3), 3), Disposition::Pass);
        assert_eq!(a.on_local_event(&key_event(tab, true, 4), 4), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(tab, false, 5), 5), Disposition::Swallow);
        assert_eq!(a.on_local_event(&key_event(shift, false, 6), 6), Disposition::Pass);
        assert!(a.drain_outputs().iter().any(|o| matches!(
            o,
            Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Step { reverse: true }))
        )));

        // Right Arrow 前进、Left Arrow 后退、Escape 取消（先松开 Shift 以避免命中全局紧急暂停 Ctrl+Alt+Shift+Esc）。
        assert_eq!(
            a.on_local_event(&key_event(KEY_RIGHT, true, 7), 7),
            Disposition::Swallow
        );
        assert_eq!(
            a.on_local_event(&key_event(KEY_RIGHT, false, 8), 8),
            Disposition::Swallow
        );
        assert_eq!(a.on_local_event(&key_event(KEY_LEFT, true, 9), 9), Disposition::Swallow);
        assert_eq!(
            a.on_local_event(&key_event(KEY_LEFT, false, 10), 10),
            Disposition::Swallow
        );
        assert_eq!(
            a.on_local_event(&key_event(KeyCode::ESCAPE, true, 11), 11),
            Disposition::Swallow
        );
        assert_eq!(
            a.on_local_event(&key_event(KeyCode::ESCAPE, false, 12), 12),
            Disposition::Swallow
        );
        let outs = a.drain_outputs();
        assert!(
            outs.iter()
                .any(|o| matches!(o, Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Cancel))))
        );

        // 取消之后再松开修饰键不能再发出 Commit。
        a.on_local_event(&key_event(alt, false, 13), 13);
        a.on_local_event(&key_event(ctrl, false, 14), 14);
        assert!(
            !a.drain_outputs()
                .iter()
                .any(|o| matches!(o, Output::Status(StatusEvent::TaskSwitcher(TaskSwitcherEvent::Commit))))
        );
    }

    #[test]
    fn activate_projected_portal_switches_from_local_and_physical_peer() {
        let (mut a, mut b, mut c) = make_trio();
        let a_id = dev(1);
        let b_id = dev(2);
        let c_id = dev(3);
        a.set_projected_portals(vec![ProjectedPortal {
            session_id: 77,
            target_device: c_id,
            target_display: Some("C0".into()),
            target_display_id: 0,
            local_viewport: Rect::new(200.0, 150.0, 800.0, 450.0),
            active: false,
            fullscreen: false,
        }]);
        let _ = a.drain_outputs();

        // 从物理焦点 B 直接切换到投射传送门 C：应先收回本地再激活 session 77。
        a.move_pointer_to(b_id).unwrap();
        deliver(&mut a, &mut [&mut b, &mut c]);
        deliver(&mut b, &mut [&mut a, &mut c]);
        assert_eq!(a.focus().holder, b_id);
        assert_eq!(a.active_projected_portal(), None);
        let _ = a.drain_outputs();

        a.activate_projected_portal(77).unwrap();
        deliver(&mut a, &mut [&mut b, &mut c]);
        deliver(&mut c, &mut [&mut a, &mut b]);
        assert_eq!(a.active_projected_portal(), Some(77));
        assert_eq!(a.focus().holder, c_id);

        // 再跳回物理模式 B：A 向当前焦点持有者 C 发送 MovePointer(B)，由 C 向 B/A 发送 FocusEnter/FocusState。
        a.move_pointer_to(b_id).unwrap();
        deliver(&mut a, &mut [&mut b, &mut c]);
        deliver(&mut c, &mut [&mut a, &mut b]);
        deliver(&mut b, &mut [&mut a, &mut c]);
        assert_eq!(a.active_projected_portal(), None);
        assert_eq!(a.focus().holder, b_id);

        // 再跳回本机 A。
        a.move_pointer_to(a_id).unwrap();
        assert_eq!(a.focus().holder, a_id);
        assert_eq!(a.active_projected_portal(), None);

        // 从本机 A 直接激活投射传送门 77。
        a.activate_projected_portal(77).unwrap();
        assert_eq!(a.active_projected_portal(), Some(77));
        assert_eq!(a.focus().holder, c_id);
    }
}
