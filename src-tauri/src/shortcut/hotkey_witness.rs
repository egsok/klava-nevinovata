//! Diagnostic: a second look at Ctrl+Space that doesn't depend on the hook.
//!
//! Windows doesn't call a low-level hook for input going to a window with
//! higher rights, and drops a hook that answers too slowly. A press lost that
//! way leaves no trace in the hook, but still shows in the system's key state.
//! When the hook does its job it swallows Space, which then never reads as down.

use std::time::{Duration, Instant};

use log::debug;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_SPACE,
};

/// Long enough for the hook's own event to arrive first.
const SETTLE: Duration = Duration::from_millis(30);
/// A press the hook reported this recently explains the keys being down.
const RECENT_PRESS: Duration = Duration::from_secs(1);
const FOREGROUND_CHECK: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct HotkeyWitness {
    down_since: Option<Instant>,
    reported: bool,
    last_press: Option<Instant>,
    foreground_checked: Option<Instant>,
    foreground_elevated: bool,
}

impl HotkeyWitness {
    /// The hook reported the hotkey going down.
    pub(super) fn hook_saw_press(&mut self) {
        self.last_press = Some(Instant::now());
    }

    /// Call on every pass of the manager loop.
    pub(super) fn poll(&mut self) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let now = Instant::now();
        if self
            .foreground_checked
            .is_none_or(|at| now.duration_since(at) >= FOREGROUND_CHECK)
        {
            self.foreground_checked = Some(now);
            let elevated = crate::utils::foreground_is_elevated_quiet();
            if elevated != self.foreground_elevated {
                self.foreground_elevated = elevated;
                debug!("hotkey_witness foreground_elevated={elevated}");
            }
        }
        if self.missed(is_down(VK_CONTROL) && is_down(VK_SPACE), now) {
            debug!(
                "hotkey_witness ctrl+space is down but the hook reported no press; foreground_elevated={}",
                crate::utils::foreground_is_elevated_quiet()
            );
        }
    }

    /// True once per hold that the hook didn't report.
    fn missed(&mut self, both_down: bool, now: Instant) -> bool {
        if !both_down {
            self.down_since = None;
            self.reported = false;
            return false;
        }
        let since = *self.down_since.get_or_insert(now);
        if self.reported || now.duration_since(since) < SETTLE {
            return false;
        }
        self.reported = true;
        self.last_press
            .is_none_or(|at| now.duration_since(at) >= RECENT_PRESS)
    }
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: GetAsyncKeyState accepts a virtual-key code, no pointers.
    // The high bit means down now.
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_an_unseen_hold_once() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut witness = HotkeyWitness::default();
        assert!(!witness.missed(true, at(0)));
        assert!(witness.missed(true, at(40)));
        assert!(!witness.missed(true, at(80)));
        assert!(!witness.missed(false, at(100)));
        assert!(!witness.missed(true, at(200)));
        assert!(witness.missed(true, at(240)));
    }

    #[test]
    fn a_press_the_hook_saw_is_not_reported() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut witness = HotkeyWitness {
            last_press: Some(start),
            ..Default::default()
        };
        assert!(!witness.missed(true, at(5)));
        assert!(!witness.missed(true, at(60)));
        assert!(!witness.missed(true, at(1500)));
    }
}
