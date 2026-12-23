//! Diagnostic: Ctrl+Space presses that reached the hook but matched no hotkey.
//!
//! Only Ctrl and Space are ever reported, and Space only next to a Ctrl press;
//! any other key just ends the attempt being tracked.

use crate::types::{Key, KeyEvent, Modifiers};

/// How far apart the two keys may be and still count as one attempt.
const NEAR_MS: u32 = 200;
/// A lone Ctrl held longer than this isn't a tap.
const MAX_TAP_MS: u32 = 1000;

/// An attempt at Ctrl+Space that didn't trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NearMiss {
    /// Ctrl was tapped and no other key was seen meanwhile.
    CtrlAlone { held_ms: u32 },
    /// Space arrived after Ctrl was already up.
    SpaceAfterCtrl { gap_ms: u32 },
    /// Space arrived before Ctrl was down.
    SpaceBeforeCtrl { gap_ms: u32 },
    /// Both were down, but the modifiers matched no hotkey.
    OtherModifiers { modifiers: Modifiers },
}

#[derive(Default)]
pub(crate) struct NearMissDetector {
    /// When the Ctrl held now went down, while no other key joined it.
    lone_ctrl_down: Option<u32>,
    lone_ctrl_up: Option<u32>,
    bare_space_down: Option<u32>,
    space_held: bool,
}

impl NearMissDetector {
    /// `hotkey_pressed`: whether a hotkey is down once `event` was processed.
    pub(crate) fn observe(&mut self, event: &KeyEvent, hotkey_pressed: bool) -> Option<NearMiss> {
        let Some(trace) = event.trace else {
            // A mouse button: Ctrl+click isn't a lone Ctrl.
            self.forget();
            return None;
        };
        // Handy's own paste sends Ctrl too.
        if trace.injected == Some(true) {
            return None;
        }
        // Only reconciled releases have no time; they aren't key presses.
        let Some(now) = trace.event_ms else {
            self.forget();
            return None;
        };
        match (event.key, event.changed_modifier) {
            (None, Some(changed)) if Modifiers::CTRL.contains(changed) => {
                if event.is_key_down {
                    let gap = self
                        .bare_space_down
                        .take()
                        .map(|down| now.wrapping_sub(down))
                        .filter(|gap| *gap <= NEAR_MS);
                    self.lone_ctrl_up = None;
                    self.lone_ctrl_down = gap.is_none().then_some(now);
                    gap.map(|gap_ms| NearMiss::SpaceBeforeCtrl { gap_ms })
                } else {
                    let held_ms = now.wrapping_sub(self.lone_ctrl_down.take()?);
                    if held_ms > MAX_TAP_MS {
                        return None;
                    }
                    self.lone_ctrl_up = Some(now);
                    Some(NearMiss::CtrlAlone { held_ms })
                }
            }
            (Some(Key::Space), _) => {
                let repeat = std::mem::replace(&mut self.space_held, event.is_key_down);
                if !event.is_key_down || repeat {
                    return None;
                }
                let ctrl_up = self.lone_ctrl_up;
                self.forget();
                if hotkey_pressed {
                    return None;
                }
                if event.modifiers.intersects(Modifiers::CTRL) {
                    return Some(NearMiss::OtherModifiers {
                        modifiers: event.modifiers,
                    });
                }
                let gap = ctrl_up
                    .map(|up| now.wrapping_sub(up))
                    .filter(|gap| *gap <= NEAR_MS);
                if gap.is_none() {
                    self.bare_space_down = Some(now);
                }
                gap.map(|gap_ms| NearMiss::SpaceAfterCtrl { gap_ms })
            }
            _ => {
                if event.is_key_down {
                    self.forget();
                }
                None
            }
        }
    }

    fn forget(&mut self) {
        self.lone_ctrl_down = None;
        self.lone_ctrl_up = None;
        self.bare_space_down = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::HookTrace;

    const CTRL: Modifiers = Modifiers::CTRL_LEFT;
    const NONE: Modifiers = Modifiers::empty();

    fn event(key: Option<Key>, down: bool, modifiers: Modifiers, at: u32) -> KeyEvent {
        let changed = key.is_none().then_some(CTRL);
        KeyEvent {
            modifiers,
            key,
            is_key_down: down,
            changed_modifier: changed,
            trace: Some(HookTrace {
                source: "key",
                changed,
                modifiers,
                injected: Some(false),
                extra_info_present: false,
                event_ms: Some(at),
                hook_ms: at,
            }),
        }
    }

    fn run(events: &[(KeyEvent, bool)]) -> Vec<NearMiss> {
        let mut detector = NearMissDetector::default();
        events
            .iter()
            .filter_map(|(event, pressed)| detector.observe(event, *pressed))
            .collect()
    }

    #[test]
    fn a_working_hotkey_is_not_a_near_miss() {
        let space = Some(Key::Space);
        assert!(run(&[
            (event(None, true, CTRL, 0), false),
            (event(space, true, CTRL, 40), true),
            (event(space, true, CTRL, 540), true),
            // Ctrl goes up first and the held Space keeps repeating.
            (event(None, false, NONE, 600), false),
            (event(space, true, NONE, 640), false),
            (event(space, false, NONE, 700), false),
        ])
        .is_empty());
    }

    #[test]
    fn half_pressed_attempts_are_reported() {
        let space = Some(Key::Space);
        assert_eq!(
            run(&[
                (event(None, true, CTRL, 0), false),
                (event(None, false, NONE, 90), false),
                (event(space, true, NONE, 110), false),
            ]),
            [
                NearMiss::CtrlAlone { held_ms: 90 },
                NearMiss::SpaceAfterCtrl { gap_ms: 20 }
            ]
        );
        assert_eq!(
            run(&[
                (event(space, true, NONE, 0), false),
                (event(None, true, CTRL, 30), false),
                (event(None, false, NONE, 90), false),
            ]),
            [NearMiss::SpaceBeforeCtrl { gap_ms: 30 }]
        );
        let modifiers = CTRL | Modifiers::SHIFT_LEFT;
        assert_eq!(
            run(&[(event(space, true, modifiers, 0), false)]),
            [NearMiss::OtherModifiers { modifiers }]
        );
    }

    #[test]
    fn typing_and_other_shortcuts_are_ignored() {
        let space = Some(Key::Space);
        assert!(run(&[
            (event(None, true, CTRL, 0), false),
            (event(Some(Key::C), true, CTRL, 50), false),
            (event(None, false, NONE, 90), false),
            (event(space, true, NONE, 120), false),
            (event(space, false, NONE, 180), false),
            (event(Some(Key::A), true, NONE, 200), false),
            (event(None, true, CTRL, 2000), false),
            (event(None, false, NONE, 4000), false),
        ])
        .is_empty());
    }

    #[test]
    fn a_ctrl_click_is_not_a_lone_ctrl() {
        let mut click = event(Some(Key::MouseLeft), true, CTRL, 40);
        click.trace = None;
        assert!(run(&[
            (event(None, true, CTRL, 0), false),
            (click, false),
            (event(None, false, NONE, 90), false),
        ])
        .is_empty());
    }

    #[test]
    fn injected_keys_are_ignored() {
        let mut down = event(None, true, CTRL, 0);
        let mut up = event(None, false, NONE, 50);
        for event in [&mut down, &mut up] {
            event.trace.as_mut().unwrap().injected = Some(true);
        }
        assert!(run(&[(down, false), (up, false)]).is_empty());
    }
}
