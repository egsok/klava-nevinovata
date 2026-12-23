//! Core types for keyboard shortcuts

mod hotkey;
mod key;
mod modifiers;

#[cfg(windows)]
pub use hotkey::HookTrace;

pub use hotkey::{Hotkey, HotkeyEvent, HotkeyId, HotkeyState, KeyEvent};
pub use key::Key;
pub use modifiers::Modifiers;
