// SPDX-License-Identifier: Apache-2.0

//! Pressing Enter at a live ISO's boot menu (ISO templates, spec
//! 2026-12-21). Menus such as GRUB's or isolinux's may wait without a
//! countdown. A-VM takes a screenshot every [`SHOT_EVERY`]; once two in a row
//! are the same, the menu is drawn and Enter is pressed. If the screen has
//! not changed [`RECHECK_AFTER`] later, Enter is pressed again, at most
//! [`MAX_PRESSES`] times. After [`WINDOW`] pressing stops either way. The
//! same rule as Simple-OS's `tools/qemu-test.sh`, with one addition: the
//! firmware (SeaBIOS's banner, OVMF's logo) always draws before the boot
//! loader, so a still screen counts as the menu only once the screen has
//! changed since the launch, or after [`FIRST_SCREEN_GRACE`] of the first
//! picture standing still.
//!
//! An ISO template with a serial console login edits the kernel line
//! instead of pressing Enter ([`edit_keys`]), so that systemd starts a
//! login on the second serial port.

use avm_domain::KernelEdit;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

/// How often the screen is looked at.
pub const SHOT_EVERY: Duration = Duration::from_secs(2);
/// How long after a press the screen must have changed.
pub const RECHECK_AFTER: Duration = Duration::from_secs(3);
/// The most presses.
pub const MAX_PRESSES: u32 = 3;
/// How long the menu is handled at most.
pub const WINDOW: Duration = Duration::from_secs(60);
/// How often a counting-down menu gets [`COUNTDOWN_STOP_KEY`] at most.
pub const MAX_COUNTDOWN_STOPS: u32 = 8;
/// A key GRUB and isolinux menus ignore except that it stops their
/// countdown; unlike the arrows it leaves the default entry selected.
pub const COUNTDOWN_STOP_KEY: &str = "f12";
/// How often the edit is tried when its editor did not open.
pub const MAX_EDITS: u32 = 3;
/// How long the very first picture must stand still to count as the menu.
pub const FIRST_SCREEN_GRACE: Duration = Duration::from_secs(20);
/// What A-VM appends to the kernel line: systemd then starts a login on
/// the second serial port, and nothing else changes.
pub const SERIAL_GETTY_ARG: &str = " systemd.wants=serial-getty@ttyS1.service";
/// How long to wait after opening the boot loader's editor.
const EDITOR_OPENS: Duration = Duration::from_secs(1);

/// One step of a key sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStep {
    /// A key or chord, as `send_key` takes it.
    Key(String),
    Pause(Duration),
}

/// The pause between the keys of a typed sequence.
pub const KEY_PAUSE: Duration = Duration::from_millis(100);

/// Types [`edit_keys`] with `send_key`, pausing between keys. Once the
/// editor should be open, `shot` fingerprints the screen: if it still shows
/// `menu` (the menu's fingerprint), the editor did not open, nothing more is
/// typed and this returns `false`. A failed key is not an error here: the
/// login wait then times out and keeps the screen.
pub fn type_edit(
    edit: &KernelEdit,
    menu: Option<u64>,
    send_key: &mut dyn FnMut(&str),
    shot: &mut dyn FnMut() -> Option<u64>,
) -> bool {
    let mut checked = false;
    for step in edit_keys(edit) {
        match step {
            KeyStep::Key(k) => {
                send_key(&k);
                std::thread::sleep(KEY_PAUSE);
            }
            KeyStep::Pause(d) => {
                std::thread::sleep(d);
                if !checked {
                    checked = true;
                    if menu.is_some() && shot() == menu {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// The keys that put [`SERIAL_GETTY_ARG`] on the default entry's kernel
/// line and boot it.
pub fn edit_keys(edit: &KernelEdit) -> Vec<KeyStep> {
    let key = |k: &str| KeyStep::Key(k.to_owned());
    let typed = crate::keytext::keys_for(SERIAL_GETTY_ARG)
        .expect("SERIAL_GETTY_ARG is typeable")
        .into_iter()
        .map(KeyStep::Key);
    match edit {
        KernelEdit::Grub { line } => {
            let mut keys = vec![key("e"), KeyStep::Pause(EDITOR_OPENS)];
            keys.extend((0..*line).map(|_| key("down")));
            keys.push(key("end"));
            keys.extend(typed);
            keys.push(key("f10"));
            keys
        }
        KernelEdit::Isolinux => {
            let mut keys = vec![key("tab"), KeyStep::Pause(EDITOR_OPENS), key("end")];
            keys.extend(typed);
            keys.push(key("ret"));
            keys
        }
    }
}

/// What to do after a screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Wait,
    PressEnter,
    /// Type the kernel line edit ([`edit_keys`]); the handling ends unless
    /// [`BootMenu::editor_did_not_open`] says otherwise.
    EditKernelLine,
    /// Press [`COUNTDOWN_STOP_KEY`]: the screen changes while an edit waits.
    StopCountdown,
    Done,
}

/// A fingerprint of a screenshot's bytes.
pub fn fingerprint(png: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    png.hash(&mut h);
    h.finish()
}

/// The boot-menu handling of one launch.
#[derive(Debug)]
pub struct BootMenu {
    until: Instant,
    edit: bool,
    /// The first picture and when it was seen.
    first: Option<(u64, Instant)>,
    changed_once: bool,
    last: Option<u64>,
    pressed: Option<(u64, Instant)>,
    presses: u32,
    countdown_stops: u32,
    edits: u32,
    edit_screen: Option<u64>,
    done: bool,
}

impl BootMenu {
    /// With `edit`, the one press is the kernel line edit.
    pub fn new(now: Instant, edit: bool) -> BootMenu {
        BootMenu {
            until: now + WINDOW,
            edit,
            first: None,
            changed_once: false,
            last: None,
            pressed: None,
            presses: 0,
            countdown_stops: 0,
            edits: 0,
            edit_screen: None,
            done: false,
        }
    }

    /// The screen the last [`MenuAction::EditKernelLine`] was decided on.
    pub fn screen_before_edit(&self) -> Option<u64> {
        self.edit_screen
    }

    /// The editor did not open: try again on the next still screen, at most
    /// [`MAX_EDITS`] times in all.
    pub fn editor_did_not_open(&mut self) {
        if self.edits < MAX_EDITS {
            self.done = false;
            self.last = None;
        }
    }

    /// Whether the handling has ended.
    pub fn done(&self) -> bool {
        self.done
    }

    /// Called with a fresh screen fingerprint (`None`: no screenshot).
    pub fn next(&mut self, now: Instant, fingerprint: Option<u64>) -> MenuAction {
        if self.done {
            return MenuAction::Done;
        }
        if now >= self.until {
            self.done = true;
            return MenuAction::Done;
        }
        let Some(fp) = fingerprint else {
            return MenuAction::Wait;
        };
        match self.first {
            None => self.first = Some((fp, now)),
            Some((first, _)) if first != fp => self.changed_once = true,
            Some(_) => {}
        }
        match self.pressed {
            Some((before, _)) if fp != before => {
                // The menu reacted.
                self.done = true;
                MenuAction::Done
            }
            Some((_, at)) if now.duration_since(at) < RECHECK_AFTER => MenuAction::Wait,
            Some(_) if self.presses >= MAX_PRESSES => {
                self.done = true;
                MenuAction::Done
            }
            Some(_) => self.press(fp, now),
            None if self.last == Some(fp) && self.past_the_firmware(now) => self.press(fp, now),
            None => {
                let moving = self.last.is_some_and(|l| l != fp);
                self.last = Some(fp);
                if self.edit
                    && moving
                    && self.changed_once
                    && self.countdown_stops < MAX_COUNTDOWN_STOPS
                {
                    self.countdown_stops += 1;
                    MenuAction::StopCountdown
                } else {
                    MenuAction::Wait
                }
            }
        }
    }

    fn past_the_firmware(&self, now: Instant) -> bool {
        self.changed_once
            || self
                .first
                .is_some_and(|(_, at)| now.duration_since(at) >= FIRST_SCREEN_GRACE)
    }

    fn press(&mut self, fp: u64, now: Instant) -> MenuAction {
        if self.edit {
            self.done = true;
            self.edits += 1;
            self.edit_screen = Some(fp);
            return MenuAction::EditKernelLine;
        }
        self.pressed = Some((fp, now));
        self.presses += 1;
        MenuAction::PressEnter
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn presses_enter_when_two_shots_match() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        assert_eq!(m.next(at(t, 0), Some(1)), MenuAction::Wait);
        assert_eq!(m.next(at(t, 2), Some(2)), MenuAction::Wait);
        assert_eq!(m.next(at(t, 4), Some(2)), MenuAction::PressEnter);
        assert!(!m.done());
    }

    #[test]
    fn done_when_the_screen_changes_after_the_press() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        m.next(at(t, 0), Some(1));
        m.next(at(t, 2), Some(2));
        assert_eq!(m.next(at(t, 4), Some(2)), MenuAction::PressEnter);
        assert_eq!(m.next(at(t, 6), Some(3)), MenuAction::Done);
        assert!(m.done());
        assert_eq!(m.next(at(t, 8), Some(3)), MenuAction::Done);
    }

    #[test]
    fn presses_again_at_most_three_times() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        let presses = (0..30)
            .map(|i| m.next(at(t, 2 * i), Some(7)))
            .take_while(|a| *a != MenuAction::Done)
            .filter(|a| *a == MenuAction::PressEnter)
            .count();
        assert_eq!(presses, MAX_PRESSES as usize);
        assert!(m.done());
    }

    #[test]
    fn waits_after_a_press_before_judging() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        m.next(at(t, 0), Some(4));
        m.next(at(t, 2), Some(5));
        assert_eq!(m.next(at(t, 4), Some(5)), MenuAction::PressEnter);
        // One second later the screen may not have redrawn yet.
        assert_eq!(m.next(at(t, 5), Some(5)), MenuAction::Wait);
        assert_eq!(m.next(at(t, 7), Some(5)), MenuAction::PressEnter);
    }

    #[test]
    fn gives_up_after_the_window() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        for i in 0..30 {
            assert_eq!(m.next(at(t, 2 * i), None), MenuAction::Wait);
        }
        assert_eq!(m.next(at(t, 61), None), MenuAction::Done);
        assert!(m.done());
    }

    #[test]
    fn a_still_firmware_screen_is_not_the_menu() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        for secs in [0, 2, 4] {
            assert_eq!(m.next(at(t, secs), Some(1)), MenuAction::Wait);
        }
        assert_eq!(m.next(at(t, 6), Some(2)), MenuAction::Wait);
        assert_eq!(m.next(at(t, 8), Some(2)), MenuAction::PressEnter);
        assert_eq!(m.next(at(t, 11), Some(3)), MenuAction::Done);
    }

    #[test]
    fn a_menu_that_was_there_first_is_pressed_after_the_grace() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, false);
        for i in 0..10 {
            assert_eq!(
                m.next(at(t, 2 * i), Some(7)),
                MenuAction::Wait,
                "at {} s",
                2 * i
            );
        }
        assert_eq!(m.next(at(t, 20), Some(7)), MenuAction::PressEnter);
    }

    #[test]
    fn an_edit_replaces_the_press() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, true);
        let actions: Vec<_> = [1, 2, 2, 2, 2, 3, 3]
            .iter()
            .enumerate()
            .map(|(i, fp)| m.next(at(t, 2 * i as u64), Some(*fp)))
            .collect();
        assert_eq!(
            actions
                .iter()
                .filter(|a| **a == MenuAction::EditKernelLine)
                .count(),
            1,
            "{actions:?}"
        );
        assert!(!actions.contains(&MenuAction::PressEnter), "{actions:?}");
        assert!(m.done());
    }

    /// A menu that counts down never stands still, and would boot without
    /// the edit: a harmless key stops its countdown first.
    #[test]
    fn a_counting_down_menu_is_stopped_before_the_edit() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, true);
        let actions: Vec<_> = [1, 2, 3, 4, 5, 5]
            .iter()
            .enumerate()
            .map(|(i, fp)| m.next(at(t, 2 * i as u64), Some(*fp)))
            .collect();
        assert_eq!(actions[0], MenuAction::Wait, "{actions:?}");
        assert!(
            actions[1..5]
                .iter()
                .all(|a| *a == MenuAction::StopCountdown),
            "{actions:?}"
        );
        assert_eq!(actions[5], MenuAction::EditKernelLine, "{actions:?}");
        // Pressing Enter needs no such key: a countdown boots the default.
        let mut m = BootMenu::new(t, false);
        let actions: Vec<_> = (0..5).map(|i| m.next(at(t, 2 * i), Some(i))).collect();
        assert!(!actions.contains(&MenuAction::StopCountdown), "{actions:?}");
        // At most MAX_COUNTDOWN_STOPS of them.
        let mut m = BootMenu::new(t, true);
        let stops = (0..29)
            .filter(|i| m.next(at(t, 2 * i), Some(*i)) == MenuAction::StopCountdown)
            .count();
        assert_eq!(stops, MAX_COUNTDOWN_STOPS as usize);
    }

    #[test]
    fn an_edit_whose_editor_did_not_open_is_tried_again() {
        let t = Instant::now();
        let mut m = BootMenu::new(t, true);
        m.next(at(t, 0), Some(1));
        m.next(at(t, 2), Some(2));
        let mut edits = 0;
        for i in 2..29 {
            if m.next(at(t, 2 * i), Some(2)) == MenuAction::EditKernelLine {
                edits += 1;
                assert_eq!(m.screen_before_edit(), Some(2));
                m.editor_did_not_open();
            }
        }
        assert_eq!(edits, MAX_EDITS as usize);
        assert!(m.done());
    }

    #[test]
    fn an_editor_that_does_not_open_gets_no_more_keys() {
        let edit = KernelEdit::Isolinux;
        let mut sent = Vec::new();
        let opened = type_edit(
            &edit,
            Some(5),
            &mut |k| sent.push(k.to_owned()),
            &mut || Some(5),
        );
        assert!(!opened);
        assert_eq!(sent, ["tab"]);
        let mut sent = Vec::new();
        let opened = type_edit(
            &edit,
            Some(5),
            &mut |k| sent.push(k.to_owned()),
            &mut || Some(6),
        );
        assert!(opened);
        assert_eq!(sent.last().map(String::as_str), Some("ret"));
        assert!(sent.len() > 3);
    }

    #[test]
    fn edit_keys_for_grub_and_isolinux() {
        let pause = KeyStep::Pause(Duration::from_secs(1));
        let key = |k: &str| KeyStep::Key(k.to_owned());
        let grub = edit_keys(&KernelEdit::Grub { line: 2 });
        assert_eq!(
            grub[..5],
            [
                key("e"),
                pause.clone(),
                key("down"),
                key("down"),
                key("end")
            ]
        );
        assert_eq!(grub.last(), Some(&key("f10")));
        let isolinux = edit_keys(&KernelEdit::Isolinux);
        assert_eq!(isolinux[..3], [key("tab"), pause, key("end")]);
        assert_eq!(isolinux.last(), Some(&key("ret")));
        // The text between is SERIAL_GETTY_ARG, typed.
        let typed: Vec<_> = crate::keytext::keys_for(SERIAL_GETTY_ARG)
            .unwrap()
            .into_iter()
            .map(KeyStep::Key)
            .collect();
        assert_eq!(isolinux[3..isolinux.len() - 1], typed[..]);
    }

    #[test]
    fn fingerprints_tell_screens_apart() {
        assert_eq!(fingerprint(b"abc"), fingerprint(b"abc"));
        assert_ne!(fingerprint(b"abc"), fingerprint(b"abd"));
    }
}
