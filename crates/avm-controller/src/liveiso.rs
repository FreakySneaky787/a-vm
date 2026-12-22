// SPDX-License-Identifier: Apache-2.0

//! Readiness of a live ISO's VM (ISO templates, spec 2026-12-21). Such a
//! guest has no SSH access: it is ready once a text appears on its first
//! serial port, or, without a ready text, once the boot menu is passed and
//! the screen has stood still for [`STILL_FOR`]. "Still" allows two images
//! alternating, as a blinking cursor gives; a clock that ticks is not
//! still, and such an ISO needs a ready text.

use std::time::{Duration, Instant};

/// How long the screen must stand still without a ready text.
pub(crate) const STILL_FOR: Duration = Duration::from_secs(10);
/// How often a waiting caller looks again.
pub(crate) const TICK: Duration = Duration::from_secs(2);

/// How readiness is decided, for `vm.show`.
pub(crate) fn readiness_check(live: &avm_domain::LiveIso) -> String {
    if let Some(user) = &live.login_user {
        return format!("login prompt on the second serial line (user {user})");
    }
    match &live.ready_text {
        Some(t) => format!("serial text {t:?}"),
        None if live.boot_menu_enter => "boot menu passed, then a still screen".into(),
        None => "a still screen".into(),
    }
}

/// A waiting stage for a failure message ("… the {stage}"), with a hint
/// where the stage can depend on the guest's screen.
pub(crate) fn waiting_message(stage: &str) -> String {
    match stage {
        "still screen" => "the still screen (a blinking cursor is fine, but a clock or \
                           an animation never stands still: give the template a ready text)"
            .into(),
        "login prompt" => "the login prompt on the second serial line (ttyS1; if the \
                           screenshot shows the boot menu or a booted system without it, the \
                           kernel line edit did not take effect)"
            .into(),
        _ => format!("the {stage}"),
    }
}

/// Where a live ISO's VM is on its way to ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readiness {
    /// Still waiting, at this stage (`boot menu`, `ready text`, `still
    /// screen`), which failure messages name after "the".
    Waiting(&'static str),
    Ready,
}

/// The readiness rule of one launch.
#[derive(Debug)]
pub(crate) struct LiveReady {
    /// Ready at the login prompt of the second serial line, whose output
    /// [`LiveReady::next`] then gets as `serial`.
    login: bool,
    ready_text: Option<String>,
    /// Since when the screen has shown at most two images, and which.
    still: Option<(Instant, Vec<u64>)>,
}

impl LiveReady {
    pub(crate) fn new(ready_text: Option<String>) -> LiveReady {
        LiveReady {
            login: false,
            ready_text,
            still: None,
        }
    }

    /// Ready at the login prompt of the second serial line, once the boot
    /// menu (with its kernel line edit) is done.
    pub(crate) fn with_login() -> LiveReady {
        LiveReady {
            login: true,
            ready_text: None,
            still: None,
        }
    }

    /// Looks at the serial output so far, a fresh screen fingerprint and
    /// whether the boot-menu handling has ended.
    pub(crate) fn next(
        &mut self,
        now: Instant,
        serial: &str,
        fingerprint: Option<u64>,
        menu_done: bool,
    ) -> Readiness {
        if self.login {
            return if !menu_done {
                Readiness::Waiting("boot menu")
            } else if crate::serialshell::at_login_prompt(serial.as_bytes()) {
                Readiness::Ready
            } else {
                Readiness::Waiting("login prompt")
            };
        }
        if let Some(text) = &self.ready_text {
            return if serial.contains(text.as_str()) {
                Readiness::Ready
            } else {
                Readiness::Waiting("ready text")
            };
        }
        if !menu_done {
            return Readiness::Waiting("boot menu");
        }
        let Some(fp) = fingerprint else {
            return Readiness::Waiting("still screen");
        };
        match &mut self.still {
            Some((since, seen)) if seen.contains(&fp) || seen.len() < 2 => {
                if !seen.contains(&fp) {
                    seen.push(fp);
                }
                if now.duration_since(*since) >= STILL_FOR {
                    return Readiness::Ready;
                }
            }
            // A first image, or a third one: the screen still changes.
            _ => self.still = Some((now, vec![fp])),
        }
        Readiness::Waiting("still screen")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: Instant, secs: u64) -> Instant {
        t + Duration::from_secs(secs)
    }

    #[test]
    fn a_login_iso_is_ready_at_its_login_prompt() {
        let t = Instant::now();
        let mut r = LiveReady::with_login();
        assert_eq!(
            r.next(at(t, 0), "", Some(1), false),
            Readiness::Waiting("boot menu")
        );
        assert_eq!(
            r.next(at(t, 2), "Welcome\r\n", Some(1), true),
            Readiness::Waiting("login prompt")
        );
        assert_eq!(
            r.next(
                at(t, 4),
                "Debian GNU/Linux 13 debian ttyS1\r\n\r\ndebian login: ",
                Some(1),
                true
            ),
            Readiness::Ready
        );
    }

    #[test]
    fn ready_on_the_ready_text() {
        let t = Instant::now();
        let mut r = LiveReady::new(Some("done failed=0".into()));
        assert_eq!(
            r.next(at(t, 0), "booting\n", Some(1), false),
            Readiness::Waiting("ready text")
        );
        assert_eq!(
            r.next(
                at(t, 2),
                "booting\nSIMPLEOS: done failed=0\n",
                Some(1),
                false
            ),
            Readiness::Ready
        );
    }

    #[test]
    fn ready_after_ten_still_seconds_once_the_menu_is_done() {
        let t = Instant::now();
        let mut r = LiveReady::new(None);
        // Three different screens: the boot still moves.
        for (secs, fp) in [(0, 1), (2, 2), (4, 3)] {
            assert_eq!(
                r.next(at(t, secs), "", Some(fp), true),
                Readiness::Waiting("still screen")
            );
        }
        assert_eq!(
            r.next(at(t, 12), "", Some(3), true),
            Readiness::Waiting("still screen")
        );
        assert_eq!(r.next(at(t, 14), "", Some(3), true), Readiness::Ready);
    }

    #[test]
    fn a_blinking_cursor_still_counts_as_a_still_screen() {
        let t = Instant::now();
        let mut r = LiveReady::new(None);
        // A cursor's blink alternates between two images.
        for secs in [0, 2, 4, 6, 8] {
            let fp = if secs % 4 == 0 { 7 } else { 8 };
            assert_eq!(
                r.next(at(t, secs), "", Some(fp), true),
                Readiness::Waiting("still screen")
            );
        }
        assert_eq!(r.next(at(t, 10), "", Some(7), true), Readiness::Ready);
        // A third image starts the wait anew.
        let mut r = LiveReady::new(None);
        r.next(at(t, 0), "", Some(7), true);
        r.next(at(t, 6), "", Some(8), true);
        assert_eq!(
            r.next(at(t, 8), "", Some(9), true),
            Readiness::Waiting("still screen")
        );
        assert_eq!(
            r.next(at(t, 12), "", Some(9), true),
            Readiness::Waiting("still screen")
        );
    }

    #[test]
    fn a_still_screen_failure_suggests_a_ready_text() {
        let m = waiting_message("still screen");
        assert!(m.starts_with("the still screen"), "{m}");
        assert!(m.contains("ready text"), "{m}");
        assert_eq!(waiting_message("ready text"), "the ready text");
    }

    #[test]
    fn a_missing_login_prompt_points_at_the_kernel_line_edit() {
        let m = waiting_message("login prompt");
        assert!(
            m.starts_with("the login prompt on the second serial line"),
            "{m}"
        );
        assert!(m.contains("kernel line edit"), "{m}");
    }

    #[test]
    fn not_ready_on_a_still_menu() {
        let t = Instant::now();
        let mut r = LiveReady::new(None);
        for i in 0..30 {
            assert_eq!(
                r.next(at(t, 2 * i), "", Some(9), false),
                Readiness::Waiting("boot menu")
            );
        }
    }
}
