//! Asks for slow clipboard pictures while the user is still dictating.
//!
//! A reliable paste first copies everything on the clipboard so it can put it
//! back. Some apps only promise their formats and encode each one on request:
//! a picture copied from Telegram comes in a dozen `image/*` encodings that
//! take seconds in total. Windows keeps a format once its owner has produced
//! it, so requesting them during the recording makes the later copy quick.
//!
//! Nothing read here is kept, and the paste still takes its own full snapshot,
//! so a stopped or outdated warm-up costs time, never clipboard content. Each
//! request holds the paste lease, so it can't get in the way of a paste or of
//! the restore after one, and the clipboard is closed between requests to let
//! other apps in.

use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use log::debug;
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner, OpenClipboard,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

use super::windows::format_name;
use crate::settings::{AppSettings, PasteMethod};

/// Pause between requests. Longer than the paste lease's poll interval, so a
/// waiting paste goes next.
const GAP: Duration = Duration::from_millis(25);
/// How often to retry when another app has the clipboard open.
const OPEN_ATTEMPTS: u32 = 5;

#[derive(Debug, PartialEq, Eq)]
enum End {
    /// Every picture format was requested.
    Done,
    /// Nobody owns the content, so there is nothing left to produce.
    NoOwner,
    /// Something else was copied meanwhile.
    OwnerChanged,
    /// A paste or its restore is running and does its own reading.
    PasteRunning,
    /// Another app kept the clipboard open.
    ClipboardBusy,
    /// Could not create a window to open the clipboard for.
    NoWindow,
}

/// Call once the recording has started. Returns at once.
pub(crate) fn start(settings: &AppSettings) {
    let pastes_via_clipboard = matches!(
        settings.paste_method,
        PasteMethod::CtrlV | PasteMethod::CtrlShiftV | PasteMethod::ShiftInsert
    );
    if !settings.reliable_paste || !pastes_via_clipboard {
        return;
    }
    let spawned = thread::Builder::new()
        .name("clipboard-warm-up".into())
        .spawn(|| {
            let started = Instant::now();
            let (requested, end) = warm_up(crate::clipboard::try_paste_lease);
            if requested > 0 {
                debug!(
                    "clipboard_warm_up requested={requested} total_ms={} end={end:?}",
                    started.elapsed().as_millis()
                );
            }
        });
    if let Err(e) = spawned {
        debug!("Could not start the clipboard warm-up: {e}");
    }
}

/// Requests the promised picture formats one by one. `lease` returns `None`
/// while a paste is running.
fn warm_up<L>(lease: impl Fn() -> Option<L>) -> (usize, End) {
    // Opening the clipboard for no window would take it away from another app
    // that did the same and is still using it.
    // SAFETY: a system class; the window is destroyed on this thread.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("HandyClipboardWarmUp"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    };
    let Ok(window) = window else {
        return (0, End::NoWindow);
    };
    let result = request_pictures(window, lease);
    let _ = unsafe { DestroyWindow(window) };
    result
}

fn request_pictures<L>(window: HWND, lease: impl Fn() -> Option<L>) -> (usize, End) {
    // SAFETY: plain clipboard queries; every successful open is closed below.
    let Ok(owner) = (unsafe { GetClipboardOwner() }) else {
        return (0, End::NoOwner);
    };
    let mut requested = HashSet::new();
    let mut failed_opens = 0;
    loop {
        let Some(held) = lease() else {
            return (requested.len(), End::PasteRunning);
        };
        if unsafe { OpenClipboard(Some(window)) }.is_err() {
            drop(held);
            failed_opens += 1;
            if failed_opens == OPEN_ATTEMPTS {
                return (requested.len(), End::ClipboardBusy);
            }
            thread::sleep(GAP);
            continue;
        }
        failed_opens = 0;
        let end = unsafe {
            let end = if GetClipboardOwner().ok() != Some(owner) {
                Some(End::OwnerChanged)
            } else if let Some(format) = next_picture_format(&requested) {
                requested.insert(format);
                // The handle belongs to the clipboard; only the owner's work
                // of producing it matters here.
                let _ = GetClipboardData(format);
                None
            } else {
                Some(End::Done)
            };
            let _ = CloseClipboard();
            end
        };
        drop(held);
        if let Some(end) = end {
            return (requested.len(), end);
        }
        thread::sleep(GAP);
    }
}

/// The first `image/*` format not requested yet. The clipboard must be open.
unsafe fn next_picture_format(requested: &HashSet<u32>) -> Option<u32> {
    let mut format = 0;
    loop {
        format = EnumClipboardFormats(format);
        if format == 0 {
            return None;
        }
        if !requested.contains(&format) && format_name(format).starts_with("image/") {
            return Some(format);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::windows::isolated::{Clip, Station};
    use super::*;

    const PICTURES: [&str; 3] = ["image/png", "image/jxl", "image/xpm"];
    const SLOW: Duration = Duration::from_millis(300);

    /// Uses a private window station, which has a clipboard of its own, so the
    /// user's clipboard is never touched. Moves the whole process there: run
    /// it alone with `--ignored --exact`.
    #[test]
    #[ignore = "moves the test process to a private window station"]
    fn warm_up_makes_the_snapshot_quick_and_loses_nothing() {
        let station = Station::enter();
        let free = || Some(());

        // Without a warm-up the snapshot waits for every encoding.
        let owner = station.copy_picture(&PICTURES, SLOW);
        let (cold, took) = station.snapshot();
        println!("cold snapshot {took:?}, {} formats", cold.len());
        assert!(took >= SLOW * 3);
        assert_eq!(owner.renders(), 4);
        for name in PICTURES.iter().copied().chain(["text/private"]) {
            assert!(cold.iter().any(|clip| clip.is_rendered(name)), "{name}");
        }
        drop(owner);

        // With one, the same content comes at once and is encoded only once.
        let owner = station.copy_picture(&PICTURES, SLOW);
        assert_eq!(warm_up(free), (3, End::Done));
        assert_eq!(owner.renders(), 3);
        let (warm, took) = station.snapshot();
        println!("warm snapshot {took:?}");
        assert!(took < Duration::from_millis(100));
        assert_eq!(owner.renders(), 4);
        assert_eq!(warm, cold);

        // It also survives a paste and the restore after it.
        assert_eq!(station.paste_and_restore(), cold);
        assert_eq!(warm_up(free), (0, End::NoOwner));
        drop(owner);

        // A copy made in the middle wins, and its content is what gets saved.
        let first = station.copy_picture(&PICTURES, SLOW);
        let warming = station.spawn(move || warm_up(free));
        thread::sleep(SLOW / 2);
        let blocked = Instant::now();
        let second = station.copy_picture(&["image/webp"], Duration::ZERO);
        println!("a copy during the warm-up waited {:?}", blocked.elapsed());
        assert_eq!(warming.join().unwrap(), (1, End::OwnerChanged));
        let (now, _) = station.snapshot();
        assert!(now.iter().any(|clip| clip.is_rendered("image/webp")));
        assert!(!now.iter().any(|clip: &Clip| clip.name == "image/png"));
        drop((first, second));

        // A paste that starts meanwhile stops it after the current request.
        let owner = station.copy_picture(&PICTURES, SLOW);
        let calls = std::cell::Cell::new(0);
        let once = || {
            calls.set(calls.get() + 1);
            (calls.get() == 1).then_some(())
        };
        assert_eq!(warm_up(once), (1, End::PasteRunning));
        assert_eq!(station.snapshot().0, cold);
        drop(owner);
    }
}
