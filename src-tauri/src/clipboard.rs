use crate::input::{self, EnigoState};
#[cfg(target_os = "linux")]
use crate::settings::TypingTool;
use crate::settings::{get_settings, AppSettings, AutoSubmitKey, ClipboardHandling, PasteMethod};
use arboard::Clipboard as ArboardClipboard;
use enigo::{Direction, Enigo, Key, Keyboard};
use log::{info, warn};
use std::borrow::Cow;
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

const PASTE_IDLE: u8 = 0;
const PASTE_OUTPUT: u8 = 1;
const PASTE_RESTORING: u8 = 2;
const PASTE_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const CLIPBOARD_BUSY: &str =
    "Pasting did not finish in time or the clipboard is busy. Try again after it finishes, or restart the app.";

static PASTE_ACTIVE: once_cell::sync::Lazy<Arc<AtomicU8>> =
    once_cell::sync::Lazy::new(|| Arc::new(AtomicU8::new(PASTE_IDLE)));

/// Shared ownership spans the paste caller and any asynchronous restoration.
/// A timeout never releases a still-running OS write to race the next paste.
pub(crate) struct PasteLease {
    active: Arc<AtomicU8>,
}

impl PasteLease {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn resume_output(&self) {
        self.active.store(PASTE_OUTPUT, Ordering::Release);
    }

    pub(crate) fn begin_restore(&self) {
        self.active.store(PASTE_RESTORING, Ordering::Release);
    }
}

impl Drop for PasteLease {
    fn drop(&mut self) {
        self.active.store(PASTE_IDLE, Ordering::Release);
    }
}

#[cfg(all(test, any(target_os = "windows", target_os = "macos")))]
pub(crate) fn isolated_paste_lease() -> Arc<PasteLease> {
    acquire_paste_lease(&Arc::new(AtomicU8::new(PASTE_IDLE)), Duration::ZERO).unwrap()
}

/// The paste lease if no paste or restore is running; never waits.
#[cfg(target_os = "windows")]
pub(crate) fn try_paste_lease() -> Option<Arc<PasteLease>> {
    acquire_free_paste_lease(&PASTE_ACTIVE)
}

fn acquire_free_paste_lease(active: &Arc<AtomicU8>) -> Option<Arc<PasteLease>> {
    active
        .compare_exchange(
            PASTE_IDLE,
            PASTE_OUTPUT,
            Ordering::Acquire,
            Ordering::Relaxed,
        )
        .is_ok()
        .then(|| {
            Arc::new(PasteLease {
                active: Arc::clone(active),
            })
        })
}

fn acquire_paste_lease(
    active: &Arc<AtomicU8>,
    timeout: Duration,
) -> Result<Arc<PasteLease>, String> {
    acquire_paste_lease_with_timeout(active, timeout, PASTE_WAIT_TIMEOUT)
}

fn acquire_paste_lease_with_timeout(
    active: &Arc<AtomicU8>,
    restore_timeout: Duration,
    wait_timeout: Duration,
) -> Result<Arc<PasteLease>, String> {
    let waiting_since = Instant::now();
    let mut restoring_since = None;
    loop {
        // This deadline spans both phases and is never reset by a transition.
        // A rejected waiter has not scheduled any clipboard or input work.
        if waiting_since.elapsed() >= wait_timeout {
            return Err(CLIPBOARD_BUSY.to_string());
        }
        if let Some(lease) = acquire_free_paste_lease(active) {
            return Ok(lease);
        }
        // Direct typing, scripts and the reliable-paste receipt window may
        // legitimately take seconds. Restoration has a separate shorter limit.
        if active.load(Ordering::Acquire) == PASTE_RESTORING {
            if restoring_since.get_or_insert_with(Instant::now).elapsed() >= restore_timeout {
                return Err(CLIPBOARD_BUSY.to_string());
            }
        } else {
            restoring_since = None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
use crate::utils::{is_gnome_wayland, is_kde_wayland, is_wayland};

enum SavedClipboard {
    Files(Vec<std::path::PathBuf>),
    Image {
        rgba: Vec<u8>,
        width: usize,
        height: usize,
    },
    Html {
        html: String,
        alt_text: Option<String>,
    },
    Text(String),
    Empty,
    Unavailable,
}

/// Reads one clipboard format, logging a warning when the read is slow.
/// `GetClipboardData` for delayed-rendered formats synchronously asks the
/// clipboard-owner application to produce the data; if that app is hung or
/// suspended the read can block for a very long time — knowing WHICH format
/// stalled identifies the guilty app.
fn timed_read<T>(format: &'static str, read: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = read();
    let elapsed = start.elapsed();
    if elapsed > Duration::from_millis(200) {
        warn!(
            "save_clipboard: reading {} took {:?} — clipboard owner app is slow to render",
            format, elapsed
        );
    }
    result
}

fn save_clipboard() -> SavedClipboard {
    let Ok(mut clipboard) = ArboardClipboard::new() else {
        return SavedClipboard::Unavailable;
    };

    if let Ok(files) = timed_read("file_list", || clipboard.get().file_list()) {
        if !files.is_empty() {
            return SavedClipboard::Files(files);
        }
    }
    if let Ok(image) = timed_read("image", || clipboard.get().image()) {
        return SavedClipboard::Image {
            rgba: image.bytes.into_owned(),
            width: image.width,
            height: image.height,
        };
    }
    if let Ok(html) = timed_read("html", || clipboard.get().html()) {
        if !html.is_empty() {
            let alt = timed_read("text", || clipboard.get().text()).ok();
            return SavedClipboard::Html {
                html,
                alt_text: alt,
            };
        }
    }
    match timed_read("text", || clipboard.get().text()) {
        Ok(text) if !text.is_empty() => SavedClipboard::Text(text),
        _ => SavedClipboard::Empty,
    }
}

/// How long `paste()` is willing to wait for the clipboard snapshot before
/// giving up on clipboard restore for this paste. Normal reads finish in
/// single-digit milliseconds; hitting this budget means the clipboard owner
/// is not responding (hung or OS-suspended app).
const SAVE_CLIPBOARD_TIMEOUT: Duration = Duration::from_millis(1000);

/// Runs `save_clipboard` on a worker thread with a timeout so a
/// non-responding clipboard owner cannot hold up the paste worker forever.
fn save_clipboard_with_timeout() -> SavedClipboard {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(save_clipboard());
    });
    match rx.recv_timeout(SAVE_CLIPBOARD_TIMEOUT) {
        Ok(saved) => saved,
        Err(_) => {
            warn!(
                "save_clipboard timed out after {:?}; pasting WITHOUT clipboard restore \
                 (previous clipboard content will be replaced by the transcription)",
                SAVE_CLIPBOARD_TIMEOUT
            );
            SavedClipboard::Unavailable
        }
    }
}

fn restore_clipboard(saved: SavedClipboard) {
    match saved {
        SavedClipboard::Unavailable => {}
        SavedClipboard::Empty => {
            if let Ok(mut clipboard) = ArboardClipboard::new() {
                let _ = clipboard.clear();
            }
        }
        SavedClipboard::Text(text) => {
            #[cfg(target_os = "linux")]
            if is_wayland() && is_wl_copy_available() {
                let _ = write_clipboard_via_wl_copy(&text);
                return;
            }
            if let Ok(mut clipboard) = ArboardClipboard::new() {
                let _ = clipboard.set_text(&text);
            }
        }
        SavedClipboard::Image {
            rgba,
            width,
            height,
        } => {
            if let Ok(mut clipboard) = ArboardClipboard::new() {
                let _ = clipboard.set_image(arboard::ImageData {
                    bytes: Cow::Owned(rgba),
                    width,
                    height,
                });
            }
        }
        SavedClipboard::Html { html, alt_text } => {
            if let Ok(mut clipboard) = ArboardClipboard::new() {
                let _ = clipboard.set_html(&html, alt_text.as_ref());
            }
        }
        SavedClipboard::Files(files) => {
            if let Ok(mut clipboard) = ArboardClipboard::new() {
                let _ = clipboard.set().file_list(&files);
            }
        }
    }
}

/// Runs `f` with the shared Enigo on the main thread (macOS TIS APIs require it)
/// and waits for the result. Runs inline if already on the main thread, so no deadlock.
fn with_enigo<T: Send + 'static>(
    app_handle: &AppHandle,
    f: impl FnOnce(&mut Enigo) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let app = app_handle.clone();
    app_handle
        .run_on_main_thread(move || {
            let result = (|| {
                let enigo_state = app
                    .try_state::<EnigoState>()
                    .ok_or("Enigo state not initialized")?;
                let mut enigo = enigo_state
                    .0
                    .lock()
                    .map_err(|e| format!("Failed to lock Enigo: {}", e))?;
                f(&mut enigo)
            })();
            let _ = tx.send(result);
        })
        .map_err(|e| format!("Failed to run input on the main thread: {}", e))?;
    // A dropped closure (event loop shutting down) closes the channel.
    rx.recv()
        .map_err(|_| "Main thread dropped the input request".to_string())?
}

fn write_text_to_clipboard(app_handle: &AppHandle, text: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if is_wayland() && is_wl_copy_available() {
        info!("Using wl-copy for clipboard write on Wayland");
        return write_clipboard_via_wl_copy(text);
    }

    app_handle
        .clipboard()
        .write_text(text)
        .map_err(|e| format!("Failed to write to clipboard: {}", e))
}

fn finish_clipboard_paste(
    paste_result: Result<(), String>,
    paste_delay_after_ms: u64,
    transaction: Arc<PasteLease>,
    restore_clipboard: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    let (finished_tx, finished_rx) = mpsc::channel();
    std::thread::spawn(move || {
        // This lease outlives the caller's timeout. No subsequent paste can
        // publish anything until the actual OS restore has returned.
        std::thread::sleep(Duration::from_millis(paste_delay_after_ms));
        transaction.begin_restore();
        restore_clipboard();
        let _ = finished_tx.send(());
    });
    if finished_rx
        .recv_timeout(
            Duration::from_millis(paste_delay_after_ms).saturating_add(SAVE_CLIPBOARD_TIMEOUT),
        )
        .is_err()
    {
        warn!("Clipboard restoration is still pending; preserving the paste result");
    }
    paste_result
}

/// Pastes text using the clipboard: saves current content, writes text, sends paste keystroke, restores clipboard.
fn paste_via_clipboard(
    text: &str,
    app_handle: &AppHandle,
    paste_method: &PasteMethod,
    paste_delays: (u64, u64),
    restore: bool,
    transaction: Arc<PasteLease>,
    #[cfg(target_os = "windows")] modifier_release: &mut input::ModifierReleaseWait,
) -> Result<(), String> {
    let (paste_delay_ms, paste_delay_after_ms) = paste_delays;
    // When the user wants the transcription to stay on the clipboard
    // (CopyToClipboard), restoring the old content right after would undo
    // that — skip the snapshot entirely.
    let saved = if restore {
        save_clipboard_with_timeout()
    } else {
        SavedClipboard::Unavailable
    };

    // Shift+Insert reads PRIMARY in many terminals and the clipboard in GUI
    // apps, so put the transcript on both. Only for Shift+Insert: Ctrl+V never
    // reads PRIMARY, and writing it replaces the user's highlighted text.
    #[cfg(target_os = "linux")]
    let saved_primary = if *paste_method == PasteMethod::ShiftInsert {
        let saved = crate::primary_selection::read();
        match crate::primary_selection::write(text) {
            Ok(()) => Some(saved),
            Err(e) => {
                log::warn!("Could not put the transcript on the primary selection: {e}");
                None
            }
        }
    } else {
        None
    };

    // Write text to clipboard first
    #[cfg(target_os = "linux")]
    if let Err(e) = write_text_to_clipboard(app_handle, text) {
        if let Some(saved) = saved_primary {
            crate::primary_selection::restore(saved);
        }
        return Err(e);
    }
    #[cfg(not(target_os = "linux"))]
    write_text_to_clipboard(app_handle, text)?;

    std::thread::sleep(Duration::from_millis(paste_delay_ms));

    // Stay on the worker thread. A release during the existing paste delay
    // needs no additional wait, and the main thread remains free to run.
    #[cfg(target_os = "windows")]
    modifier_release.wait();

    // Capture key injection errors so restoration is scheduled on both paths.
    let paste_result = (|| -> Result<(), String> {
        // Send paste key combo
        #[cfg(target_os = "linux")]
        let key_combo_sent = try_send_key_combo_linux(paste_method);

        #[cfg(not(target_os = "linux"))]
        let key_combo_sent = false;

        // Fall back to enigo if no native tool handled it
        if !key_combo_sent {
            let paste_method = *paste_method;
            with_enigo(app_handle, move |enigo| match paste_method {
                // The legacy path cannot detect a mistimed chord, so it keeps the
                // conservative 100ms modifier hold.
                PasteMethod::CtrlV => input::send_paste_ctrl_v(enigo, 100),
                PasteMethod::CtrlShiftV => input::send_paste_ctrl_shift_v(enigo, 100),
                PasteMethod::ShiftInsert => input::send_paste_shift_insert(enigo, 100),
                _ => Err("Invalid paste method for clipboard paste".into()),
            })?;
        }

        Ok(())
    })();

    let has_saved_clipboard = !matches!(saved, SavedClipboard::Unavailable);
    #[cfg(target_os = "linux")]
    let has_saved_clipboard = has_saved_clipboard || (restore && saved_primary.is_some());
    if !has_saved_clipboard {
        return paste_result;
    }

    // Preserve every supported clipboard format even when key injection fails.
    // Restoration stays off the main thread so a slow clipboard owner cannot
    // freeze the hotkey pipeline.
    finish_clipboard_paste(paste_result, paste_delay_after_ms, transaction, move || {
        let start = Instant::now();
        restore_clipboard(saved);
        if start.elapsed() > Duration::from_millis(500) {
            warn!("restore_clipboard took {:?}", start.elapsed());
        }
        #[cfg(target_os = "linux")]
        if let Some(saved) = saved_primary {
            crate::primary_selection::restore(saved);
        }
    })
}

/// Sends the paste key combination with the first Linux-native tool that works.
/// A tool that is installed but fails (ydotool without its daemon, wtype on a
/// compositor without the virtual-keyboard protocol) hands over to the next one.
/// Returns `false` when none of them sent it, so the caller falls back to enigo.
#[cfg(target_os = "linux")]
fn try_send_key_combo_linux(paste_method: &PasteMethod) -> bool {
    type SendKeyCombo = fn(&PasteMethod) -> Result<(), String>;
    let mut tools: Vec<(&str, SendKeyCombo)> = Vec::new();
    if is_wayland() {
        // Wayland: prefer wtype (but not on KDE or GNOME), then dotool, then ydotool
        // Note: wtype doesn't work on KDE (no zwp_virtual_keyboard_manager_v1 support)
        // or on GNOME/Mutter (same reason — Mutter deliberately does not implement
        // the virtual-keyboard-v1 protocol).
        if !is_kde_wayland() && !is_gnome_wayland() && is_wtype_available() {
            tools.push(("wtype", send_key_combo_via_wtype));
        }
        if is_dotool_available() {
            tools.push(("dotool", send_key_combo_via_dotool));
        }
    } else if is_xdotool_available() {
        // X11: prefer xdotool, then ydotool
        tools.push(("xdotool", send_key_combo_via_xdotool));
    }
    if is_ydotool_available() {
        tools.push(("ydotool", send_key_combo_via_ydotool));
    }

    for (name, send) in tools {
        info!("Using {} for key combo", name);
        match send(paste_method) {
            Ok(()) => return true,
            Err(e) => log::warn!("{} could not send the paste keys: {}", name, e),
        }
    }

    false
}

/// Attempts to type text directly using Linux-native tools.
/// Returns `Ok(true)` if a native tool handled it, `Ok(false)` to fall back to enigo.
#[cfg(target_os = "linux")]
fn try_direct_typing_linux(text: &str, preferred_tool: TypingTool) -> Result<bool, String> {
    // If user specified a tool, try only that one
    if preferred_tool != TypingTool::Auto {
        return match preferred_tool {
            TypingTool::Wtype if is_wtype_available() => {
                info!("Using user-specified wtype");
                type_text_via_wtype(text)?;
                Ok(true)
            }
            TypingTool::Kwtype if is_kwtype_available() => {
                info!("Using user-specified kwtype");
                type_text_via_kwtype(text)?;
                Ok(true)
            }
            TypingTool::Dotool if is_dotool_available() => {
                info!("Using user-specified dotool");
                type_text_via_dotool(text)?;
                Ok(true)
            }
            TypingTool::Ydotool if is_ydotool_available() => {
                info!("Using user-specified ydotool");
                type_text_via_ydotool(text)?;
                Ok(true)
            }
            TypingTool::Xdotool if is_xdotool_available() => {
                info!("Using user-specified xdotool");
                type_text_via_xdotool(text)?;
                Ok(true)
            }
            _ => Err(format!(
                "Typing tool {:?} is not available on this system",
                preferred_tool
            )),
        };
    }

    // Auto mode - existing fallback chain
    if is_wayland() {
        // KDE Wayland: prefer kwtype (uses KDE Fake Input protocol, supports umlauts)
        if is_kde_wayland() && is_kwtype_available() {
            info!("Using kwtype for direct text input on KDE Wayland");
            type_text_via_kwtype(text)?;
            return Ok(true);
        }
        // Wayland: prefer wtype, then dotool, then ydotool
        // Note: wtype doesn't work on KDE (no zwp_virtual_keyboard_manager_v1 support)
        // or on GNOME/Mutter (same reason — Mutter deliberately does not implement
        // the virtual-keyboard-v1 protocol).
        if !is_kde_wayland() && !is_gnome_wayland() && is_wtype_available() {
            info!("Using wtype for direct text input");
            type_text_via_wtype(text)?;
            return Ok(true);
        }
        if is_dotool_available() {
            info!("Using dotool for direct text input");
            type_text_via_dotool(text)?;
            return Ok(true);
        }
        if is_ydotool_available() {
            info!("Using ydotool for direct text input");
            type_text_via_ydotool(text)?;
            return Ok(true);
        }
    } else {
        // X11: prefer xdotool, then ydotool
        if is_xdotool_available() {
            info!("Using xdotool for direct text input");
            type_text_via_xdotool(text)?;
            return Ok(true);
        }
        if is_ydotool_available() {
            info!("Using ydotool for direct text input");
            type_text_via_ydotool(text)?;
            return Ok(true);
        }
    }

    Ok(false)
}

/// Returns the list of available typing tools on this system.
/// Always includes "auto" as the first entry.
#[cfg(target_os = "linux")]
pub fn get_available_typing_tools() -> Vec<String> {
    let mut tools = vec!["auto".to_string()];
    if is_wtype_available() {
        tools.push("wtype".to_string());
    }
    if is_kwtype_available() {
        tools.push("kwtype".to_string());
    }
    if is_dotool_available() {
        tools.push("dotool".to_string());
    }
    if is_ydotool_available() {
        tools.push("ydotool".to_string());
    }
    if is_xdotool_available() {
        tools.push("xdotool".to_string());
    }
    tools
}

/// Check if wtype is available (Wayland text input tool)
#[cfg(target_os = "linux")]
fn is_wtype_available() -> bool {
    Command::new("which")
        .arg("wtype")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Check if dotool is available (another Wayland text input tool)
#[cfg(target_os = "linux")]
fn is_dotool_available() -> bool {
    Command::new("which")
        .arg("dotool")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum YdotoolKeySyntax {
    Symbolic,
    RawKeycodes,
}

#[cfg(target_os = "linux")]
const YDOTOOL_UNKNOWN_HELP_FALLBACK: YdotoolKeySyntax = YdotoolKeySyntax::RawKeycodes;

#[cfg(target_os = "linux")]
static YDOTOOL_KEY_SYNTAX: OnceLock<YdotoolKeySyntax> = OnceLock::new();

/// Classifies `ydotool key --help` output without relying on version or distro metadata.
#[cfg(target_os = "linux")]
fn classify_ydotool_key_syntax(help: &str) -> Option<YdotoolKeySyntax> {
    let help = help.to_ascii_lowercase();

    // Check modern markers first in case a future help message mentions the legacy syntax.
    if help.contains("syntax: <keycode>:<pressed>")
        || help.contains("[keycodes]")
        || help.contains("using raw keycodes")
    {
        Some(YdotoolKeySyntax::RawKeycodes)
    } else if help.contains("separated by plus (+)")
        || (help.contains("<key sequence>") && help.contains("alt+r"))
    {
        Some(YdotoolKeySyntax::Symbolic)
    } else {
        None
    }
}

/// A `ydotool` command that can reach ydotoold when `YDOTOOL_SOCKET` is not set
/// (autostart, desktop launcher): distro packages put the socket in different
/// places, such as /tmp on Fedora and /run/ydotoold on NixOS.
#[cfg(target_os = "linux")]
fn ydotool_command() -> Command {
    let mut command = Command::new("ydotool");
    if std::env::var_os("YDOTOOL_SOCKET").is_none_or(|v| v.is_empty()) {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        let candidates = [
            format!("{runtime_dir}/.ydotool_socket"),
            "/tmp/.ydotool_socket".to_string(),
            "/run/ydotoold/socket".to_string(),
        ];
        // Only trust sockets owned by root or by us: /tmp is world-writable.
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::getuid() };
        if let Some(socket) = candidates
            .iter()
            .find(|p| std::fs::metadata(p).is_ok_and(|m| m.uid() == 0 || m.uid() == uid))
        {
            command.env("YDOTOOL_SOCKET", socket);
        }
    }
    command
}

/// Detects and caches a recognized ydotool key syntax. Unknown or failed probes are not cached,
/// allowing a transient daemon or PATH problem to recover on a later paste attempt.
#[cfg(target_os = "linux")]
fn detect_ydotool_key_syntax() -> YdotoolKeySyntax {
    if let Some(syntax) = YDOTOOL_KEY_SYNTAX.get() {
        return *syntax;
    }

    match ydotool_command().args(["key", "--help"]).output() {
        Ok(output) => {
            // ydotool 0.x writes help to stderr and its exit status varies by build.
            let mut help = String::from_utf8_lossy(&output.stdout).into_owned();
            if !help.is_empty() && !output.stderr.is_empty() {
                help.push('\n');
            }
            help.push_str(&String::from_utf8_lossy(&output.stderr));

            if let Some(syntax) = classify_ydotool_key_syntax(&help) {
                *YDOTOOL_KEY_SYNTAX.get_or_init(|| {
                    info!("Detected ydotool key syntax: {:?}", syntax);
                    syntax
                })
            } else {
                // Preserve Handy's existing behavior and compatibility with current ydotool.
                log::warn!(
                    "Could not recognize ydotool key --help output (exit status {:?}); using raw-keycode syntax",
                    output.status.code()
                );
                YDOTOOL_UNKNOWN_HELP_FALLBACK
            }
        }
        Err(error) => {
            log::warn!(
                "Could not query ydotool key syntax: {}; using raw-keycode syntax",
                error
            );
            YDOTOOL_UNKNOWN_HELP_FALLBACK
        }
    }
}

/// ydotool prints its errors, such as a missing ydotoold, on stdout rather than stderr.
#[cfg(target_os = "linux")]
fn ydotool_error(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let message = [stderr.trim(), stdout.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!("ydotool failed ({}): {}", output.status, message)
}

/// Check if ydotool is available (uinput-based, works on both Wayland and X11)
#[cfg(target_os = "linux")]
fn is_ydotool_available() -> bool {
    Command::new("which")
        .arg("ydotool")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn is_xdotool_available() -> bool {
    Command::new("which")
        .arg("xdotool")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Check if kwtype is available (KDE Wayland virtual keyboard input tool)
#[cfg(target_os = "linux")]
fn is_kwtype_available() -> bool {
    Command::new("which")
        .arg("kwtype")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Check if wl-copy is available (Wayland clipboard tool)
#[cfg(target_os = "linux")]
fn is_wl_copy_available() -> bool {
    Command::new("which")
        .arg("wl-copy")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Type text directly via wtype on Wayland.
#[cfg(target_os = "linux")]
fn type_text_via_wtype(text: &str) -> Result<(), String> {
    let output = Command::new("wtype")
        .arg("--") // Protect against text starting with -
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute wtype: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("wtype failed: {}", stderr));
    }

    Ok(())
}

/// Type text directly via xdotool on X11.
#[cfg(target_os = "linux")]
fn type_text_via_xdotool(text: &str) -> Result<(), String> {
    let output = Command::new("xdotool")
        .arg("type")
        .arg("--clearmodifiers")
        .arg("--")
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute xdotool: {}", e))?;

    // `--clearmodifiers` restores the modifiers that were held when xdotool
    // started. If the user releases one while xdotool is typing, that synthetic
    // restore can leave the modifier latched on the XTEST keyboard (#1817).
    // Release both sides of Handy's supported push-style modifiers to clear any
    // stale restore. Lock keys are intentionally excluded because key events
    // toggle them.
    //
    // The release is unconditional, so it can make a modifier that is still
    // physically held appear released until the next physical event. This is
    // preferable to leaving a synthetic modifier latched system-wide.
    //
    // Clean up before checking the typing status because xdotool may have
    // changed modifier state before returning an error. Cleanup remains
    // best-effort because the text may already have been partially or fully
    // typed, but failures are logged so they can be diagnosed.
    match Command::new("xdotool")
        .arg("keyup")
        .args([
            "Control_L",
            "Control_R",
            "Shift_L",
            "Shift_R",
            "Alt_L",
            "Alt_R",
            "Super_L",
            "Super_R",
        ])
        .output()
    {
        Ok(cleanup_output) if !cleanup_output.status.success() => {
            let stderr = String::from_utf8_lossy(&cleanup_output.stderr);
            log::warn!(
                "xdotool modifier cleanup failed with status {:?}: {}",
                cleanup_output.status.code(),
                stderr.trim()
            );
        }
        Err(error) => log::warn!("Failed to execute xdotool modifier cleanup: {}", error),
        _ => {}
    }

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("xdotool failed: {}", stderr));
    }

    Ok(())
}

/// Builds the dotool stdin script that types `text`.
///
/// dotool reads one command per line, so each line of `text` gets its own
/// `type` command and line breaks are sent as `key enter`, like the other
/// typing tools do. Otherwise everything after the first newline would be run
/// as dotool commands instead of being typed.
#[cfg(target_os = "linux")]
fn dotool_type_script(text: &str) -> String {
    let mut script = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            script.push_str("key enter\n");
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !line.is_empty() {
            script.push_str("type ");
            script.push_str(line);
            script.push('\n');
        }
    }
    script
}

/// Type text directly via dotool (works on both Wayland and X11 via uinput).
#[cfg(target_os = "linux")]
fn type_text_via_dotool(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = Command::new("dotool")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn dotool: {}", e))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(dotool_type_script(text).as_bytes())
            .map_err(|e| format!("Failed to write to dotool stdin: {}", e))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("Failed to wait for dotool: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("dotool failed: {}", stderr));
    }

    Ok(())
}

/// Type text directly via ydotool (uinput-based, requires ydotoold daemon).
#[cfg(target_os = "linux")]
fn type_text_via_ydotool(text: &str) -> Result<(), String> {
    let output = ydotool_command()
        .arg("type")
        .arg("--")
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute ydotool: {}", e))?;

    if !output.status.success() {
        return Err(ydotool_error(&output));
    }

    Ok(())
}

/// Type text directly via kwtype (KDE Wayland virtual keyboard, uses KDE Fake Input protocol).
#[cfg(target_os = "linux")]
fn type_text_via_kwtype(text: &str) -> Result<(), String> {
    let output = Command::new("kwtype")
        .arg("--")
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute kwtype: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("kwtype failed: {}", stderr));
    }

    Ok(())
}

/// Write text to clipboard via wl-copy (Wayland clipboard tool).
/// Uses Stdio::null() to avoid blocking on repeated calls — wl-copy forks a
/// daemon that inherits piped fds, causing read_to_end to hang indefinitely.
#[cfg(target_os = "linux")]
fn write_clipboard_via_wl_copy(text: &str) -> Result<(), String> {
    use std::process::Stdio;
    let status = Command::new("wl-copy")
        .arg("--")
        .arg(text)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to execute wl-copy: {}", e))?;

    if !status.success() {
        return Err("wl-copy failed".into());
    }

    Ok(())
}

/// Send a key combination (e.g., Ctrl+V) via wtype on Wayland.
#[cfg(target_os = "linux")]
fn send_key_combo_via_wtype(paste_method: &PasteMethod) -> Result<(), String> {
    let args: Vec<&str> = match paste_method {
        PasteMethod::CtrlV => vec!["-M", "ctrl", "-k", "v", "-m", "ctrl"],
        PasteMethod::ShiftInsert => vec!["-M", "shift", "-k", "Insert", "-m", "shift"],
        PasteMethod::CtrlShiftV => vec![
            "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl",
        ],
        _ => return Err("Unsupported paste method".into()),
    };

    let output = Command::new("wtype")
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to execute wtype: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("wtype failed: {}", stderr));
    }

    Ok(())
}

/// Send a key combination (e.g., Ctrl+V) via dotool.
#[cfg(target_os = "linux")]
fn send_key_combo_via_dotool(paste_method: &PasteMethod) -> Result<(), String> {
    let command;
    match paste_method {
        PasteMethod::CtrlV => command = "echo key ctrl+v | dotool",
        PasteMethod::ShiftInsert => command = "echo key shift+insert | dotool",
        PasteMethod::CtrlShiftV => command = "echo key ctrl+shift+v | dotool",
        _ => return Err("Unsupported paste method".into()),
    }
    use std::process::Stdio;
    let status = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to execute dotool: {}", e))?;
    if !status.success() {
        return Err("dotool failed".into());
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn ydotool_key_args(
    paste_method: &PasteMethod,
    syntax: YdotoolKeySyntax,
) -> Result<&'static [&'static str], String> {
    let args = match (paste_method, syntax) {
        (PasteMethod::CtrlV, YdotoolKeySyntax::Symbolic) => &["key", "ctrl+v"][..],
        (PasteMethod::CtrlShiftV, YdotoolKeySyntax::Symbolic) => &["key", "ctrl+shift+v"][..],
        (PasteMethod::ShiftInsert, YdotoolKeySyntax::Symbolic) => &["key", "shift+insert"][..],
        (PasteMethod::CtrlV, YdotoolKeySyntax::RawKeycodes) => {
            &["key", "29:1", "47:1", "47:0", "29:0"][..]
        }
        (PasteMethod::CtrlShiftV, YdotoolKeySyntax::RawKeycodes) => {
            &["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"][..]
        }
        (PasteMethod::ShiftInsert, YdotoolKeySyntax::RawKeycodes) => {
            &["key", "42:1", "110:1", "110:0", "42:0"][..]
        }
        _ => return Err("Unsupported paste method".into()),
    };

    Ok(args)
}

/// Send a key combination (e.g., Ctrl+V) via ydotool (requires ydotoold daemon).
#[cfg(target_os = "linux")]
fn send_key_combo_via_ydotool(paste_method: &PasteMethod) -> Result<(), String> {
    let syntax = detect_ydotool_key_syntax();
    let args = ydotool_key_args(paste_method, syntax)?;

    let output = ydotool_command()
        .args(args)
        .output()
        .map_err(|e| format!("Failed to execute ydotool: {}", e))?;

    if !output.status.success() {
        return Err(ydotool_error(&output));
    }

    Ok(())
}

/// Send a key combination (e.g., Ctrl+V) via xdotool on X11.
#[cfg(target_os = "linux")]
fn send_key_combo_via_xdotool(paste_method: &PasteMethod) -> Result<(), String> {
    let key_combo = match paste_method {
        PasteMethod::CtrlV => "ctrl+v",
        PasteMethod::CtrlShiftV => "ctrl+shift+v",
        PasteMethod::ShiftInsert => "shift+Insert",
        _ => return Err("Unsupported paste method".into()),
    };

    let output = Command::new("xdotool")
        .arg("key")
        .arg("--clearmodifiers")
        .arg(key_combo)
        .output()
        .map_err(|e| format!("Failed to execute xdotool: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("xdotool failed: {}", stderr));
    }

    Ok(())
}

/// Pastes text by invoking an external script.
/// The script receives the text to paste as a single argument.
fn paste_via_external_script(text: &str, script_path: &str) -> Result<(), String> {
    info!("Pasting via external script: {}", script_path);

    // Do not capture the script's stdio. Wayland clipboard helpers such as
    // wl-copy may fork a background selection daemon that inherits those file
    // descriptors; waiting for captured output would then block until the
    // clipboard selection is replaced instead of returning after the script
    // itself exits.
    use std::process::Stdio;
    let status = Command::new(script_path)
        .arg(text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to execute external script '{}': {}", script_path, e))?;

    if !status.success() {
        return Err(format!(
            "External script '{}' failed with exit code {:?}",
            script_path,
            status.code()
        ));
    }

    Ok(())
}

/// Types text directly by simulating individual key presses.
fn paste_direct(
    text: &str,
    app_handle: &AppHandle,
    #[cfg(target_os = "linux")] typing_tool: TypingTool,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        if try_direct_typing_linux(text, typing_tool)? {
            return Ok(());
        }
        info!("Falling back to enigo for direct text input");
    }

    let text = text.to_string();
    with_enigo(app_handle, move |enigo| {
        input::paste_text_direct(enigo, &text)
    })
}

pub(crate) fn send_return_key(enigo: &mut Enigo, key_type: AutoSubmitKey) -> Result<(), String> {
    match key_type {
        AutoSubmitKey::Enter => {
            enigo
                .key(Key::Return, Direction::Press)
                .map_err(|e| format!("Failed to press Return key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Release)
                .map_err(|e| format!("Failed to release Return key: {}", e))?;
        }
        AutoSubmitKey::CtrlEnter => {
            enigo
                .key(Key::Control, Direction::Press)
                .map_err(|e| format!("Failed to press Control key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Press)
                .map_err(|e| format!("Failed to press Return key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Release)
                .map_err(|e| format!("Failed to release Return key: {}", e))?;
            enigo
                .key(Key::Control, Direction::Release)
                .map_err(|e| format!("Failed to release Control key: {}", e))?;
        }
        AutoSubmitKey::CmdEnter => {
            enigo
                .key(Key::Meta, Direction::Press)
                .map_err(|e| format!("Failed to press Meta/Cmd key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Press)
                .map_err(|e| format!("Failed to press Return key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Release)
                .map_err(|e| format!("Failed to release Return key: {}", e))?;
            enigo
                .key(Key::Meta, Direction::Release)
                .map_err(|e| format!("Failed to release Meta/Cmd key: {}", e))?;
        }
    }

    Ok(())
}

fn should_send_auto_submit(auto_submit: bool, paste_method: PasteMethod) -> bool {
    auto_submit && paste_method != PasteMethod::None
}

/// What [`paste`] did with the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteOutcome {
    Pasted,
    /// The focused window takes no input from Handy, so nothing arrived.
    Blocked,
}

/// Whether `paste_method` works by sending keystrokes to the focused window.
fn sends_keys(paste_method: PasteMethod) -> bool {
    match paste_method {
        PasteMethod::Direct
        | PasteMethod::CtrlV
        | PasteMethod::CtrlShiftV
        | PasteMethod::ShiftInsert => true,
        PasteMethod::None | PasteMethod::ExternalScript => false,
    }
}

/// Pastes `text` into the focused app. Call from a worker thread, never the main
/// thread: it sleeps between steps (input injection hops via `with_enigo`).
pub fn paste(text: String, app_handle: AppHandle) -> Result<PasteOutcome, String> {
    let transaction = acquire_paste_lease(&PASTE_ACTIVE, Duration::from_secs(1))?;
    let settings = get_settings(&app_handle);

    // Windows drops the keystrokes Handy sends to an elevated window and may
    // not say so, so ask before pasting instead of trusting the result. The
    // paste still runs as usual; only what Handy reports changes.
    let blocked =
        sends_keys(settings.paste_method) && crate::utils::foreground_window_is_elevated();
    let result = paste_as_configured(text, app_handle, settings, transaction);
    if !blocked {
        return result.map(|()| PasteOutcome::Pasted);
    }
    if let Err(e) = result {
        log::warn!("Paste into an elevated window failed: {e}");
    }
    Ok(PasteOutcome::Blocked)
}

fn paste_as_configured(
    text: String,
    app_handle: AppHandle,
    settings: AppSettings,
    transaction: Arc<PasteLease>,
) -> Result<(), String> {
    let paste_method = settings.paste_method;
    let paste_delay_ms = settings.paste_delay_ms;
    let paste_delay_after_ms = settings.paste_delay_after_ms;

    // Append trailing space if setting is enabled
    let text = if settings.append_trailing_space {
        format!("{} ", text)
    } else {
        text
    };

    info!(
        "Using paste method: {:?}, delay before: {}ms, delay after: {}ms",
        paste_method, paste_delay_ms, paste_delay_after_ms
    );

    // Perform the paste operation
    match paste_method {
        PasteMethod::None => {
            info!("PasteMethod::None selected - skipping paste action");
        }
        PasteMethod::Direct => {
            paste_direct(
                &text,
                &app_handle,
                #[cfg(target_os = "linux")]
                settings.typing_tool,
            )?;
        }
        PasteMethod::CtrlV | PasteMethod::CtrlShiftV | PasteMethod::ShiftInsert => {
            // The reliable attempt and legacy fallback share one release deadline.
            #[cfg(target_os = "windows")]
            let mut modifier_release = input::ModifierReleaseWait::new();
            // Debug-gated receipt-sequenced paste (#502): restore the clipboard
            // after the target actually reads the transcript, not on a timer.
            // On success it fully handles the paste (including auto-submit and
            // clipboard handling) asynchronously; on failure fall through to
            // the legacy path untouched.
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if settings.reliable_paste {
                // Wait before the main-thread transaction publishes the text
                // and injects the chord; never hold up its message pump.
                #[cfg(target_os = "windows")]
                modifier_release.wait();

                // Runs entirely on the main thread, as it requires.
                let (text, app) = (text.clone(), app_handle.clone());
                let (auto_submit, auto_submit_key, clipboard_handling) = (
                    settings.auto_submit,
                    settings.auto_submit_key,
                    settings.clipboard_handling,
                );
                let reliable_transaction = Arc::clone(&transaction);
                let queued = Instant::now();
                let reliable_result = with_enigo(&app_handle, move |enigo| {
                    log::debug!(
                        "paste_queue main_thread_wait_ms={}",
                        queued.elapsed().as_millis()
                    );
                    crate::paste_tx::try_reliable_paste(
                        &text,
                        &app,
                        &paste_method,
                        enigo,
                        auto_submit,
                        auto_submit_key,
                        clipboard_handling,
                        reliable_transaction,
                    )
                });
                match reliable_result {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        // A failed reliable publish may already have restored
                        // its snapshot before returning. Legacy now owns output.
                        transaction.resume_output();
                        log::warn!("Reliable paste unavailable ({e}); falling back to legacy paste")
                    }
                }
            }
            let restore = settings.clipboard_handling != ClipboardHandling::CopyToClipboard;
            paste_via_clipboard(
                &text,
                &app_handle,
                &paste_method,
                (paste_delay_ms, paste_delay_after_ms),
                restore,
                Arc::clone(&transaction),
                #[cfg(target_os = "windows")]
                &mut modifier_release,
            )?
        }
        PasteMethod::ExternalScript => {
            let script_path = settings
                .external_script_path
                .as_ref()
                .filter(|p| !p.is_empty())
                .ok_or("External script path is not configured")?;
            paste_via_external_script(&text, script_path)?;
        }
    }

    if should_send_auto_submit(settings.auto_submit, paste_method) {
        std::thread::sleep(Duration::from_millis(50));
        let auto_submit_key = settings.auto_submit_key;
        if let Err(error) = with_enigo(&app_handle, move |enigo| {
            send_return_key(enigo, auto_submit_key)
        }) {
            log::warn!("Paste succeeded, but auto-submit failed: {error}");
        }
    }

    // After pasting, optionally copy to clipboard based on settings
    if settings.clipboard_handling == ClipboardHandling::CopyToClipboard {
        write_text_to_clipboard(&app_handle, &text)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn busy_output_wait_is_bounded_and_never_pastes_after_rejection() {
        assert_eq!(PASTE_WAIT_TIMEOUT, Duration::from_secs(30));
        let active = Arc::new(AtomicU8::new(PASTE_IDLE));
        let holder = acquire_paste_lease(&active, Duration::ZERO).unwrap();
        let waiting = Arc::clone(&active);
        let pasted = Arc::new(AtomicBool::new(false));
        let worker_pasted = Arc::clone(&pasted);
        let (result_tx, result_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = acquire_paste_lease_with_timeout(
                &waiting,
                Duration::from_secs(1),
                Duration::from_millis(40),
            )
            .map(|_lease| worker_pasted.store(true, Ordering::Release));
            result_tx.send(result).unwrap();
        });
        let result = result_rx.recv_timeout(Duration::from_secs(2));
        // Release even on a regression, so the test can join the waiter.
        drop(holder);
        worker.join().unwrap();
        assert_eq!(result.unwrap(), Err(CLIPBOARD_BUSY.to_string()));
        assert!(!pasted.load(Ordering::Acquire));
        assert_eq!(active.load(Ordering::Acquire), PASTE_IDLE);
    }

    #[test]
    fn restore_wait_also_obeys_the_total_deadline() {
        let active = Arc::new(AtomicU8::new(PASTE_IDLE));
        let holder = acquire_paste_lease(&active, Duration::ZERO).unwrap();
        holder.begin_restore();
        let waiting = Arc::clone(&active);
        let (result_tx, result_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = acquire_paste_lease_with_timeout(
                &waiting,
                Duration::from_secs(10),
                Duration::from_millis(40),
            );
            assert!(result_tx.send(result.map(|_| ())).is_ok());
        });
        let result = result_rx.recv_timeout(Duration::from_secs(2));
        drop(holder);
        worker.join().unwrap();
        assert_eq!(result.unwrap(), Err(CLIPBOARD_BUSY.to_string()));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn restore_then_legacy_fallback_resumes_output_under_the_same_lease() {
        let active = Arc::new(AtomicU8::new(PASTE_IDLE));
        let holder = acquire_paste_lease(&active, Duration::ZERO).unwrap();
        holder.begin_restore();
        assert_eq!(active.load(Ordering::Acquire), PASTE_RESTORING);
        assert_eq!(
            acquire_paste_lease(&active, Duration::ZERO)
                .err()
                .as_deref(),
            Some(CLIPBOARD_BUSY)
        );
        holder.resume_output();
        assert_eq!(active.load(Ordering::Acquire), PASTE_OUTPUT);
        // Restoring's zero budget no longer rejects output, but the total
        // deadline still does; resuming never releases the active lease.
        assert_eq!(
            acquire_paste_lease_with_timeout(&active, Duration::ZERO, Duration::from_millis(20))
                .err()
                .as_deref(),
            Some(CLIPBOARD_BUSY)
        );
        assert_eq!(active.load(Ordering::Acquire), PASTE_OUTPUT);
        drop(holder);
        assert!(acquire_paste_lease(&active, Duration::ZERO).is_ok());
    }

    #[test]
    fn clipboard_restore_finishes_even_after_injection_failure() {
        for paste_result in [Ok(()), Err("input failed".to_string())] {
            let expected = paste_result.clone();
            let active = Arc::new(AtomicU8::new(PASTE_IDLE));
            let transaction = acquire_paste_lease(&active, Duration::ZERO).unwrap();
            let restored = Arc::new(AtomicBool::new(false));
            let restored_worker = Arc::clone(&restored);
            assert_eq!(
                finish_clipboard_paste(paste_result, 0, transaction, move || {
                    restored_worker.store(true, Ordering::Release);
                }),
                expected
            );
            assert!(restored.load(Ordering::Acquire));
        }
    }

    #[test]
    fn timed_out_restore_keeps_next_paste_out_until_its_actual_write_finishes() {
        let active = Arc::new(AtomicU8::new(PASTE_IDLE));
        let transaction = acquire_paste_lease(&active, Duration::ZERO).unwrap();
        let clipboard = Arc::new(std::sync::Mutex::new("transcript A".to_string()));
        let clipboard_a = Arc::clone(&clipboard);
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let result = finish_clipboard_paste(Ok(()), 0, Arc::clone(&transaction), move || {
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            *clipboard_a.lock().unwrap() = "original".into();
            done_tx.send(()).unwrap();
        });
        assert_eq!(result, Ok(()));
        drop(transaction); // The original caller has already returned.
        assert!(acquire_paste_lease(&active, Duration::ZERO).is_err());
        assert_eq!(*clipboard.lock().unwrap(), "transcript A");
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let _b = acquire_paste_lease(&active, Duration::from_secs(1)).unwrap();
        assert_eq!(*clipboard.lock().unwrap(), "original");
    }

    #[test]
    fn active_output_and_receipt_wait_outlive_restore_timeout_without_rejection() {
        // The same OUTPUT phase covers Direct/scripts and Reliable Paste's
        // receipt window. A restore timeout must not be measured against it.
        let active = Arc::new(AtomicU8::new(PASTE_IDLE));
        let caller = acquire_paste_lease(&active, Duration::ZERO).unwrap();
        let pending = Arc::clone(&caller);
        drop(caller);
        let waiting = Arc::clone(&active);
        let (result_tx, result_rx) = mpsc::channel();
        let next = std::thread::spawn(move || {
            assert!(result_tx
                .send(acquire_paste_lease(&waiting, Duration::from_millis(20)))
                .is_ok());
        });
        assert!(matches!(
            result_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        pending.begin_restore();
        drop(pending);
        assert!(result_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_ok());
        next.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    const YDOTOOL_0_1_8_HELP: &str = r#"
Usage: key [--delay <ms>] [--key-delay <ms>] [--repeat <times>] [--repeat-delay <ms>] <key sequence> ...
Each key sequence can be any number of modifiers and keys, separated by plus (+)
For example: alt+r Alt+F4 CTRL+alt+f3 aLT+1+2+3 ctrl+Backspace
"#;

    #[cfg(target_os = "linux")]
    const YDOTOOL_1_0_4_HELP: &str = r#"
Usage: key [OPTION]... [KEYCODES]...
Since there's no way to know how many keyboard layouts are there in the world,
we're using raw keycodes now.
Syntax: <keycode>:<pressed>
e.g. 28:1 28:0 means pressing on the Enter button on a standard US keyboard.
"#;

    #[cfg(target_os = "linux")]
    #[test]
    fn classifies_ydotool_0_1_8_symbolic_help() {
        assert_eq!(
            classify_ydotool_key_syntax(YDOTOOL_0_1_8_HELP),
            Some(YdotoolKeySyntax::Symbolic)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn classifies_ydotool_1_0_4_raw_keycode_help() {
        assert_eq!(
            classify_ydotool_key_syntax(YDOTOOL_1_0_4_HELP),
            Some(YdotoolKeySyntax::RawKeycodes)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unknown_ydotool_help_falls_back_to_raw_keycodes() {
        let syntax = classify_ydotool_key_syntax("unrecognized help output")
            .unwrap_or(YDOTOOL_UNKNOWN_HELP_FALLBACK);

        assert_eq!(syntax, YdotoolKeySyntax::RawKeycodes);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn generates_symbolic_ydotool_arguments_for_all_paste_methods() {
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlV, YdotoolKeySyntax::Symbolic).unwrap(),
            ["key", "ctrl+v"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlShiftV, YdotoolKeySyntax::Symbolic).unwrap(),
            ["key", "ctrl+shift+v"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::ShiftInsert, YdotoolKeySyntax::Symbolic).unwrap(),
            ["key", "shift+insert"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn generates_raw_ydotool_arguments_for_all_paste_methods() {
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlV, YdotoolKeySyntax::RawKeycodes).unwrap(),
            ["key", "29:1", "47:1", "47:0", "29:0"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlShiftV, YdotoolKeySyntax::RawKeycodes).unwrap(),
            ["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::ShiftInsert, YdotoolKeySyntax::RawKeycodes).unwrap(),
            ["key", "42:1", "110:1", "110:0", "42:0"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dotool_script_types_single_line_text_unchanged() {
        assert_eq!(dotool_type_script("hello world"), "type hello world\n");
        assert_eq!(dotool_type_script(" indented"), "type  indented\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dotool_script_does_not_run_lines_of_text_as_commands() {
        // dotool reads one command per line; text after a line break must still
        // be typed, not executed as `key`/`click` commands.
        assert_eq!(
            dotool_type_script("first line\nkey super+l\r\nclick left\n"),
            "type first line\nkey enter\ntype key super+l\nkey enter\ntype click left\nkey enter\n"
        );
    }

    #[test]
    fn auto_submit_requires_setting_enabled() {
        assert!(!should_send_auto_submit(false, PasteMethod::CtrlV));
        assert!(!should_send_auto_submit(false, PasteMethod::Direct));
    }

    #[test]
    fn auto_submit_skips_none_paste_method() {
        assert!(!should_send_auto_submit(true, PasteMethod::None));
    }

    #[test]
    fn auto_submit_runs_for_active_paste_methods() {
        assert!(should_send_auto_submit(true, PasteMethod::CtrlV));
        assert!(should_send_auto_submit(true, PasteMethod::Direct));
        assert!(should_send_auto_submit(true, PasteMethod::CtrlShiftV));
        assert!(should_send_auto_submit(true, PasteMethod::ShiftInsert));
    }

    #[cfg(unix)]
    #[test]
    fn external_script_does_not_wait_for_inherited_stdio() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;
        use std::thread;

        let script_path = std::env::temp_dir().join(format!(
            "handy-external-script-{}-{}.sh",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should be after UNIX_EPOCH")
                .as_nanos()
        ));
        fs::write(&script_path, "#!/bin/sh\nsleep 3 &\nexit 0\n").expect("write external script");
        let mut permissions = fs::metadata(&script_path)
            .expect("read external script metadata")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script_path, permissions).expect("make external script executable");

        let (sender, receiver) = mpsc::channel();
        let script_path_for_thread = script_path.clone();
        thread::spawn(move || {
            let result =
                paste_via_external_script("test", script_path_for_thread.to_str().unwrap());
            sender.send(result).expect("send script result");
        });

        let result = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("external script should return without waiting for its child");
        fs::remove_file(script_path).expect("remove external script");
        assert!(result.is_ok());
    }
}
