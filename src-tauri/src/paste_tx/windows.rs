//! Windows reliable paste.
//!
//! Publishes the transcript as a *delayed-render* clipboard format
//! (`SetClipboardData(CF_UNICODETEXT, NULL)`) owned by a hidden message-only
//! window. Windows sends the owner `WM_RENDERFORMAT` when a consumer actually
//! requests the data — that message is the read receipt. The previous
//! clipboard contents (snapshotted with full format fidelity) are restored
//! once receipts go quiet (see `paste_tx::evaluate`), guarded by the clipboard
//! sequence number so we never clobber a newer user copy.
//!
//! Threading: clipboard ownership and delayed rendering are per-thread and
//! need a message pump, so the whole transaction lives on a dedicated worker
//! thread. The calling thread only sends the paste chord once the worker
//! signals the transcript is published, then returns; the wait, guarded
//! restore and auto-submit all finish on the worker.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc::Sender, Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};

use log::{debug, error, info, warn};
use tauri::Manager;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, SetLastError, ERROR_SUCCESS, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT,
    WPARAM,
};

use super::{evaluate, send_chord, TxState, WaitDecision};
use crate::clipboard::send_return_key;
use crate::input::EnigoState;
use crate::settings::{AutoSubmitKey, ClipboardHandling, PasteMethod};
use windows::Win32::Foundation::GlobalFree;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardOwner, GetClipboardSequenceNumber, GetOpenClipboardWindow,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{
    CF_BITMAP, CF_DIB, CF_DIBV5, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT, CF_DSPTEXT,
    CF_ENHMETAFILE, CF_OWNERDISPLAY, CF_PALETTE, CF_UNICODETEXT,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, KillTimer,
    PostQuitMessage, RegisterClassW, SetTimer, SetWindowLongPtrW, GDI_IMAGE_TYPE, GWLP_USERDATA,
    HWND_MESSAGE, IMAGE_FLAGS, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROYCLIPBOARD,
    WM_RENDERALLFORMATS, WM_RENDERFORMAT, WM_TIMER, WNDCLASSW,
};

/// A clipboard format that took at least this long to read gets named in the log.
const SLOW_FORMAT: Duration = Duration::from_millis(20);

#[cfg(test)]
#[path = "isolated.rs"]
pub(super) mod isolated;

const CLASS_NAME: PCWSTR = w!("HandyPasteTxWindow");
const TIMER_ID: usize = 1;
const TIMER_INTERVAL_MS: u32 = 25;
/// How long to keep trying to put the clipboard back while another app has it
/// open. Below the second the next paste waits for a running restore.
const RESTORE_BUDGET: Duration = Duration::from_millis(500);
/// Skip clipboard formats larger than this when snapshotting.
const MAX_FORMAT_BYTES: usize = 64 * 1024 * 1024;

const IMAGE_BITMAP_TYPE: GDI_IMAGE_TYPE = GDI_IMAGE_TYPE(0);
const LR_CREATEDIBSECTION_FLAG: IMAGE_FLAGS = IMAGE_FLAGS(0x2000);

struct SavedFormat {
    format: u32,
    data: Vec<u8>,
}

// Tests substitute only the app handle; transaction ownership stays identical.
pub(super) struct WinTxShared<A = tauri::AppHandle> {
    // Keep the global paste transaction until all asynchronous OS writes finish.
    _transaction: Arc<crate::clipboard::PasteLease>,
    state: Mutex<TxState>,
    text: String,
    snapshot: Mutex<Vec<SavedFormat>>,
    /// Copied HBITMAP (as raw usize), restored via SetClipboardData.
    saved_bitmap: Mutex<Option<usize>>,
    /// Zero until the transcript is published.
    sequence: Mutex<u32>,
    /// The window that publishes the transcript, as a raw handle.
    window: AtomicIsize,
    /// When the first attempt to settle was made.
    settling_since: Mutex<Option<Instant>>,
    /// The transcript was taken off the clipboard; never render it again.
    settled: AtomicBool,
    app_handle: A,
    auto_submit: bool,
    auto_submit_key: AutoSubmitKey,
    /// ClipboardHandling::CopyToClipboard — settle by leaving the transcript
    /// on the clipboard as plain text instead of restoring the snapshot.
    preserve_transcript: bool,
}

/// What came of one attempt to settle the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Settle {
    Done,
    /// Another app has the clipboard open. Nothing was changed.
    Busy,
    /// Something else is on the clipboard now, and it stays.
    Foreign,
}

/// The transaction currently holding the clipboard, if any. A new
/// transaction settles it before snapshotting (see `flush_pending`).
static PENDING: Mutex<Option<Arc<WinTxShared>>> = Mutex::new(None);

impl<A> WinTxShared<A> {
    fn since_published(&self) -> Duration {
        self.state
            .lock()
            .map(|st| st.published_at.elapsed())
            .unwrap_or_default()
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn shared_ptr(hwnd: HWND) -> *const WinTxShared {
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WinTxShared
}

/// Sends the auto-submit Enter. Uses `try_lock` because the paste caller may
/// currently hold the enigo lock while waiting for this worker.
fn send_auto_submit(shared: &WinTxShared) {
    {
        let mut st = match shared.state.lock() {
            Ok(st) => st,
            Err(_) => return,
        };
        if st.auto_submit_sent {
            return;
        }
        st.auto_submit_sent = true;
    }
    if let Some(enigo_state) = shared.app_handle.try_state::<EnigoState>() {
        match enigo_state.0.try_lock() {
            Ok(mut enigo) => {
                let _ = send_return_key(&mut enigo, shared.auto_submit_key);
            }
            Err(_) => warn!("[reliable-paste] skipping auto-submit: input state busy"),
        }
    }
}

// Zero means no associated window or PID. The opener may be a clipboard
// manager. Windows can synthesize other formats after we supply Unicode.
unsafe fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    if !hwnd.0.is_null() {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// The executable's file name, without its path. Empty when it can't be read.
unsafe fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return String::new();
    };
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    let read = QueryFullProcessImageNameW(
        process,
        PROCESS_NAME_WIN32,
        PWSTR(buffer.as_mut_ptr()),
        &mut len,
    );
    let _ = CloseHandle(process);
    if read.is_err() {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    path.rsplit('\\').next().unwrap_or_default().to_string()
}

/// Where the time before publishing went. Reading a format can wait for the
/// app that owns the clipboard to produce it. Never holds clipboard content.
#[derive(Default)]
struct SnapshotTiming {
    formats: usize,
    bytes: usize,
    open: Duration,
    read: Duration,
    slow: Vec<(u32, Duration)>,
    picture: bool,
}

impl SnapshotTiming {
    fn record(&mut self, format: u32, took: Duration) {
        self.formats += 1;
        self.read += took;
        self.picture |= is_picture(format);
        if took >= SLOW_FORMAT {
            self.slow.push((format, took));
        }
    }

    fn summary(&self, name: impl Fn(u32) -> String) -> String {
        let slow: Vec<_> = self
            .slow
            .iter()
            .map(|(format, took)| format!("{}={}ms", name(*format), took.as_millis()))
            .collect();
        format!(
            "open_ms={} read_ms={} formats={} bytes={} picture={} slow=[{}]",
            self.open.as_millis(),
            self.read.as_millis(),
            self.formats,
            self.bytes,
            self.picture,
            slow.join(", ")
        )
    }
}

/// A registered format's name, or the number of a predefined one.
pub(super) fn format_name(format: u32) -> String {
    let mut buffer = [0u16; 128];
    let len = unsafe { GetClipboardFormatNameW(format, &mut buffer) };
    if len > 0 {
        String::from_utf16_lossy(&buffer[..len as usize])
    } else {
        format!("#{format}")
    }
}

fn is_picture(format: u32) -> bool {
    if [CF_BITMAP, CF_DIB, CF_DIBV5]
        .iter()
        .any(|picture| picture.0 as u32 == format)
    {
        return true;
    }
    let name = format_name(format);
    name == "PNG" || name.starts_with("image/")
}

fn render_summary(text: &[u16]) -> String {
    let replacements = text.iter().filter(|&&c| c == 0xfffd).count();
    format!("utf16_units={} replacements={replacements}", text.len())
}

/// Renders the promised transcript into the clipboard, which must already be
/// open: the system opens it on our behalf for WM_RENDERFORMAT; every other
/// caller has to wrap this in OpenClipboard/CloseClipboard itself.
unsafe fn render_text(shared: &WinTxShared, source: &str) {
    let wide_text = wide(&shared.text);
    let result = write_unicode(&wide_text);
    if result.is_err() || log::log_enabled!(log::Level::Debug) {
        let opener = GetOpenClipboardWindow()
            .map(|hwnd| window_pid(hwnd))
            .unwrap_or(0);
        let foreground = window_pid(GetForegroundWindow());
        let summary = render_summary(&wide_text[..wide_text.len() - 1]);
        let at = shared.since_published().as_millis();
        let details = format!("paste_render source={source} at_ms={at} format=CF_UNICODETEXT opener_pid={opener} foreground_pid={foreground} {summary}");
        match result {
            Ok(()) => debug!("{details} result=published"),
            Err((stage, err)) => warn!(
                "{details} result=failed stage={stage} hresult={:#010x}",
                err.code().0
            ),
        }
    }
}

unsafe fn write_unicode(wide_text: &[u16]) -> Result<(), (&'static str, windows::core::Error)> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(wide_text))
        .map_err(|e| ("GlobalAlloc", e))?;
    let ptr = GlobalLock(hg) as *mut u16;
    if ptr.is_null() {
        let err = windows::core::Error::from_win32();
        let _ = GlobalFree(Some(hg));
        return Err(("GlobalLock", err));
    }
    std::ptr::copy_nonoverlapping(wide_text.as_ptr(), ptr, wide_text.len());
    let _ = GlobalUnlock(hg);
    if let Err(err) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hg.0))) {
        let _ = GlobalFree(Some(hg));
        return Err(("SetClipboardData", err));
    }
    Ok(())
}

unsafe extern "system" fn paste_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let shared = shared_ptr(hwnd);
    match msg {
        WM_RENDERFORMAT => {
            if !shared.is_null() {
                let shared = &*shared;
                if let Ok(mut st) = shared.state.lock() {
                    st.record_receipt(Instant::now());
                }
                if wparam.0 as u32 == CF_UNICODETEXT.0 as u32 {
                    render_text(shared, "request");
                } else {
                    warn!(
                        "paste_render source=request format={} result=unsupported",
                        wparam.0
                    );
                }
            }
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            // Sent when the window is destroyed while an unrendered promise is
            // still on the clipboard — not a consumer read, so no receipt.
            // Unlike WM_RENDERFORMAT the system does not open the clipboard on
            // our behalf here: open it and confirm we still own it first.
            if !shared.is_null() && !(&*shared).settled.load(Ordering::Relaxed) {
                let shared = &*shared;
                if OpenClipboard(Some(hwnd)).is_ok() {
                    if GetClipboardOwner()
                        .map(|owner| owner == hwnd)
                        .unwrap_or(false)
                    {
                        render_text(shared, "shutdown");
                    }
                    let _ = CloseClipboard();
                }
            }
            LRESULT(0)
        }
        WM_DESTROYCLIPBOARD => {
            if !shared.is_null() {
                if let Ok(mut st) = (&*shared).state.lock() {
                    st.ownership_lost = true;
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if !shared.is_null() {
                on_timer(&*shared);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_window_class(hinstance: HINSTANCE) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(paste_wnd_proc),
            hInstance: hinstance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });
}

/// If a previous transaction is still holding the clipboard, settle it now so
/// the snapshot below captures the user's original clipboard content. The
/// previous worker observes `cancelled` on its next timer tick and tears down
/// without restoring.
fn flush_pending() {
    let previous = match PENDING.lock() {
        Ok(mut slot) => slot.take(),
        Err(_) => None,
    };
    let Some(previous) = previous else {
        return;
    };
    let receipt = {
        let mut st = match previous.state.lock() {
            Ok(st) => st,
            Err(_) => return,
        };
        st.cancelled = true;
        st.any_receipt_after_injection()
    };
    if previous.auto_submit && receipt {
        send_auto_submit(&previous);
    }
    let _ = retry_while_busy(|| unsafe { settle_clipboard(&previous) });
}

/// For threads with no messages to answer meanwhile.
pub(super) fn retry_while_busy(mut attempt: impl FnMut() -> Settle) -> Settle {
    let started = Instant::now();
    loop {
        let outcome = attempt();
        if outcome != Settle::Busy || started.elapsed() >= RESTORE_BUDGET {
            return outcome;
        }
        thread::sleep(Duration::from_millis(TIMER_INTERVAL_MS.into()));
    }
}

/// Opens the clipboard to settle it. Whether it still holds our transcript is
/// checked once it is open, when nobody else can change it any more. On
/// `Err` the clipboard is closed and untouched.
///
/// Opened for our window, never for none: two callers without a window don't
/// exclude each other, so we would take the clipboard away from an app that is
/// reading it. Chromium opens it without a window.
unsafe fn open_if_ours<A>(shared: &WinTxShared<A>) -> Result<(), Settle> {
    let sequence = *shared.sequence.lock().unwrap();
    let changed = || sequence != 0 && GetClipboardSequenceNumber() != sequence;
    if changed() {
        return Err(Settle::Foreign);
    }
    let window = shared.window.load(Ordering::Relaxed);
    if OpenClipboard(Some(HWND(window as *mut _))).is_err() {
        return Err(Settle::Busy);
    }
    let owner = GetClipboardOwner().map_or(0, |hwnd| hwnd.0 as isize);
    if changed() || owner != window {
        let _ = CloseClipboard();
        return Err(Settle::Foreign);
    }
    Ok(())
}

/// Settle-time clipboard handling, if the clipboard still holds our transcript:
/// restore the snapshot, or — for ClipboardHandling::CopyToClipboard — replace
/// the concealed promise with plain transcript text, so clipboard history and
/// managers record it and it survives this transaction's window going away.
unsafe fn settle_clipboard(shared: &WinTxShared) -> Settle {
    if !shared.preserve_transcript {
        return restore_snapshot(shared);
    }
    shared._transaction.begin_restore();
    if let Err(outcome) = open_if_ours(shared) {
        return outcome;
    }
    let _ = EmptyClipboard();
    shared.settled.store(true, Ordering::Relaxed);
    render_text(shared, "preserve");
    let _ = CloseClipboard();
    Settle::Done
}

/// Restores the snapshotted clipboard contents.
unsafe fn restore_snapshot<A>(shared: &WinTxShared<A>) -> Settle {
    shared._transaction.begin_restore();
    if let Err(outcome) = open_if_ours(shared) {
        return outcome;
    }
    let _ = EmptyClipboard();
    shared.settled.store(true, Ordering::Relaxed);
    let mut failed = 0;
    if let Ok(formats) = shared.snapshot.lock() {
        for saved in formats.iter() {
            if saved.data.is_empty() {
                continue;
            }
            let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, saved.data.len()) else {
                failed += 1;
                continue;
            };
            let ptr = GlobalLock(hg) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(Some(hg));
                failed += 1;
                continue;
            }
            std::ptr::copy_nonoverlapping(saved.data.as_ptr(), ptr, saved.data.len());
            let _ = GlobalUnlock(hg);
            // SetClipboardData takes ownership of the handle on success.
            if SetClipboardData(saved.format, Some(HANDLE(hg.0))).is_err() {
                let _ = GlobalFree(Some(hg));
                failed += 1;
            }
        }
    }
    if let Ok(mut bitmap) = shared.saved_bitmap.lock() {
        if let Some(raw) = bitmap.take() {
            if SetClipboardData(CF_BITMAP.0 as u32, Some(HANDLE(raw as *mut _))).is_err() {
                failed += 1;
            }
        }
    }
    let _ = CloseClipboard();
    if failed > 0 {
        warn!("[reliable-paste] {failed} clipboard format(s) could not be restored");
    }
    Settle::Done
}

unsafe fn snapshot_clipboard<A>(
    hwnd: HWND,
    shared: &WinTxShared<A>,
) -> Result<SnapshotTiming, String> {
    let mut timing = SnapshotTiming::default();
    let opening = Instant::now();
    OpenClipboard(Some(hwnd)).map_err(|e| format!("OpenClipboard failed: {e}"))?;
    timing.open = opening.elapsed();
    let mut formats = Vec::new();
    let mut format = 0u32;
    loop {
        format = EnumClipboardFormats(format);
        if format == 0 {
            break;
        }
        if format == CF_BITMAP.0 as u32 {
            // GDI object, not global memory: duplicate the handle instead.
            let reading = Instant::now();
            let data = GetClipboardData(CF_BITMAP.0 as u32);
            timing.record(format, reading.elapsed());
            if let Ok(handle) = data {
                if let Ok(copy) =
                    CopyImage(handle, IMAGE_BITMAP_TYPE, 0, 0, LR_CREATEDIBSECTION_FLAG)
                {
                    if let Ok(mut slot) = shared.saved_bitmap.lock() {
                        *slot = Some(copy.0 as usize);
                    }
                }
            }
            continue;
        }
        // Formats whose handles are not plain global memory cannot be
        // byte-copied; skipping them matches what the legacy path restored.
        if format == CF_ENHMETAFILE.0 as u32
            || format == CF_DSPENHMETAFILE.0 as u32
            || format == CF_DSPBITMAP.0 as u32
            || format == CF_DSPMETAFILEPICT.0 as u32
            || format == CF_DSPTEXT.0 as u32
            || format == CF_OWNERDISPLAY.0 as u32
            || format == CF_PALETTE.0 as u32
        {
            continue;
        }
        let reading = Instant::now();
        let data = GetClipboardData(format);
        timing.record(format, reading.elapsed());
        if let Ok(handle) = data {
            let hg = HGLOBAL(handle.0);
            let size = GlobalSize(hg);
            if size == 0 || size > MAX_FORMAT_BYTES {
                continue;
            }
            let ptr = GlobalLock(hg) as *const u8;
            if ptr.is_null() {
                continue;
            }
            let data = std::slice::from_raw_parts(ptr, size).to_vec();
            let _ = GlobalUnlock(hg);
            timing.bytes += data.len();
            formats.push(SavedFormat { format, data });
        }
    }
    let _ = CloseClipboard();
    if let Ok(mut slot) = shared.snapshot.lock() {
        *slot = formats;
    }
    Ok(timing)
}

/// Publishes the transcript as a delayed-render promise plus clipboard
/// history / cloud / monitoring opt-out markers (the same formats Chrome uses
/// for Incognito copies). Returns the new clipboard sequence number.
unsafe fn publish(hwnd: HWND) -> Result<u32, String> {
    OpenClipboard(Some(hwnd)).map_err(|e| format!("OpenClipboard failed: {e}"))?;
    let published = publish_formats();
    let closed = CloseClipboard();
    published?;
    closed.map_err(|e| format!("CloseClipboard failed: {e}"))?;
    Ok(GetClipboardSequenceNumber())
}

/// Everything `publish` does while the clipboard is open, split out so
/// `publish` closes the clipboard on every path — bailing out while holding it
/// open (and possibly already emptied) would strand the clipboard and leave
/// the legacy fallback snapshotting nothing.
unsafe fn publish_formats() -> Result<(), String> {
    EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;

    for (name, value) in [
        ("ExcludeClipboardContentFromMonitorProcessing", 1u32),
        ("CanIncludeInClipboardHistory", 0u32),
        ("CanUploadToCloudClipboard", 0u32),
    ] {
        let name_wide = wide(name);
        let format = RegisterClipboardFormatW(PCWSTR(name_wide.as_ptr()));
        if format == 0 {
            continue;
        }
        if let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<u32>()) {
            let ptr = GlobalLock(hg) as *mut u32;
            if !ptr.is_null() {
                *ptr = value;
                let _ = GlobalUnlock(hg);
                if SetClipboardData(format, Some(HANDLE(hg.0))).is_err() {
                    let _ = GlobalFree(Some(hg));
                }
            } else {
                let _ = GlobalFree(Some(hg));
            }
        }
    }

    // NULL handle = delayed rendering: we are only asked for the data (via
    // WM_RENDERFORMAT) when a consumer actually reads it. SetClipboardData
    // returns the handle it was given, so for delayed rendering success is
    // also NULL and the windows crate reports it as an Err carrying
    // GetLastError(). Only a nonzero thread error is a real failure, and the
    // thread error must be cleared first so a stale value from an earlier
    // call can't masquerade as one.
    SetLastError(ERROR_SUCCESS);
    if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, None) {
        if e.code().is_err() {
            return Err(format!("SetClipboardData failed: {e}"));
        }
    }
    Ok(())
}

fn on_timer(shared: &WinTxShared) {
    let since = *shared.settling_since.lock().unwrap();
    let since = match since {
        Some(since) => since,
        None => {
            if !finish_waiting(shared) {
                return;
            }
            let now = Instant::now();
            *shared.settling_since.lock().unwrap() = Some(now);
            now
        }
    };

    let outcome = unsafe { settle_clipboard(shared) };
    let waited = since.elapsed();
    if outcome == Settle::Busy && waited < RESTORE_BUDGET {
        // The next tick tries again. Until then this thread keeps answering
        // the app that has the clipboard open, which may be asking for the text.
        return;
    }
    match outcome {
        Settle::Done if shared.preserve_transcript => {}
        Settle::Done => info!("[reliable-paste] restored previous clipboard"),
        Settle::Busy => warn!("[reliable-paste] could not open clipboard to restore"),
        Settle::Foreign => {
            info!("[reliable-paste] clipboard changed externally; leaving it untouched")
        }
    }
    debug!(
        "paste_settle outcome={outcome:?} at_ms={} waited_ms={} foreground_pid={}",
        shared.since_published().as_millis(),
        waited.as_millis(),
        unsafe { window_pid(GetForegroundWindow()) }
    );

    if let Ok(mut slot) = PENDING.lock() {
        let is_us = slot
            .as_ref()
            .map(|pending| std::ptr::eq(Arc::as_ptr(pending), shared))
            .unwrap_or(false);
        if is_us {
            *slot = None;
        }
    }

    unsafe {
        PostQuitMessage(0);
    }
}

/// Whether the wait for the target is over. If so, says why and submits.
fn finish_waiting(shared: &WinTxShared) -> bool {
    let (receipt, ownership_lost, injection_failed) = {
        let mut st = match shared.state.lock() {
            Ok(st) => st,
            Err(_) => return false,
        };
        if !st.cancelled {
            if let WaitDecision::KeepWaiting = evaluate(&st, Instant::now()) {
                return false;
            }
            st.cancelled = true;
        }
        (
            st.any_receipt_after_injection(),
            st.ownership_lost,
            st.injection_failed,
        )
    };
    if ownership_lost {
        info!("[reliable-paste] settling: clipboard ownership lost");
    } else if receipt {
        info!("[reliable-paste] settling: reads went quiet");
    } else if injection_failed {
        info!("[reliable-paste] settling: chord injection failed, restoring quickly");
    } else {
        info!("[reliable-paste] settling: no read within timeout, restoring anyway");
    }

    // Auto-submit only once the target demonstrably read the transcript;
    // pressing Enter after an unconfirmed paste could submit stale content.
    if shared.auto_submit && receipt {
        send_auto_submit(shared);
    }
    true
}

unsafe fn destroy_window_and_shared(hwnd: HWND) {
    let ptr = shared_ptr(hwnd);
    let _ = DestroyWindow(hwnd);
    if !ptr.is_null() {
        drop(Arc::from_raw(ptr));
    }
}

fn pump_thread(shared: Arc<WinTxShared>, ready: Sender<Result<(), String>>) {
    unsafe {
        // Settle any previous transaction first so the snapshot captures the
        // user's original clipboard, not the previous transcript.
        let started = Instant::now();
        flush_pending();
        let flushed = started.elapsed();

        let hinstance = match GetModuleHandleW(PCWSTR::null()) {
            Ok(hmodule) => HINSTANCE(hmodule.0),
            Err(e) => {
                let _ = ready.send(Err(format!("GetModuleHandle failed: {e}")));
                return;
            }
        };
        ensure_window_class(hinstance);

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            w!("HandyPasteTx"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        ) {
            Ok(hwnd) => hwnd,
            Err(e) => {
                let _ = ready.send(Err(format!("CreateWindowEx failed: {e}")));
                return;
            }
        };
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            Arc::into_raw(shared.clone()) as *const _ as isize,
        );

        shared.window.store(hwnd.0 as isize, Ordering::Relaxed);

        // Read before the snapshot: publishing makes us the owner.
        let owner = GetClipboardOwner()
            .map(|hwnd| window_pid(hwnd))
            .unwrap_or(0);
        let published = match snapshot_clipboard(hwnd, &shared) {
            Ok(timing) => match publish(hwnd) {
                Ok(sequence) => {
                    debug!(
                        "paste_snapshot total_ms={} flush_ms={} owner_pid={owner} owner={:?} {}",
                        started.elapsed().as_millis(),
                        flushed.as_millis(),
                        process_name(owner),
                        timing.summary(format_name)
                    );
                    // Auto-submit waits for the same moment, so it keeps the
                    // shorter wait rather than press Enter later.
                    shared.state.lock().unwrap().restores_picture =
                        timing.picture && !shared.preserve_transcript && !shared.auto_submit;
                    Ok(sequence)
                }
                Err(e) => {
                    // publish may have emptied the clipboard before failing;
                    // put the snapshot back so the legacy fallback's own
                    // snapshot captures the user's clipboard, not an empty one.
                    let _ = retry_while_busy(|| restore_snapshot(&shared));
                    Err(e)
                }
            },
            Err(e) => Err(e),
        };
        let sequence = match published {
            Ok(sequence) => sequence,
            Err(e) => {
                destroy_window_and_shared(hwnd);
                let _ = ready.send(Err(e));
                return;
            }
        };
        *shared.sequence.lock().unwrap() = sequence;
        shared.state.lock().unwrap().published_at = Instant::now();
        if let Ok(mut slot) = PENDING.lock() {
            *slot = Some(shared.clone());
        }
        let _ = SetTimer(Some(hwnd), TIMER_ID, TIMER_INTERVAL_MS, None);
        let _ = ready.send(Ok(()));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = DispatchMessageW(&msg);
        }

        let _ = KillTimer(Some(hwnd), TIMER_ID);
        destroy_window_and_shared(hwnd);
    }
}

// Keep the lease explicit alongside the existing platform paste inputs.
#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    text: &str,
    app_handle: &tauri::AppHandle,
    paste_method: &PasteMethod,
    enigo: &mut enigo::Enigo,
    auto_submit: bool,
    auto_submit_key: AutoSubmitKey,
    clipboard_handling: ClipboardHandling,
    transaction: std::sync::Arc<crate::clipboard::PasteLease>,
) -> Result<(), String> {
    let shared = Arc::new(WinTxShared {
        _transaction: transaction,
        state: Mutex::new(TxState::new()),
        text: text.to_string(),
        snapshot: Mutex::new(Vec::new()),
        saved_bitmap: Mutex::new(None),
        sequence: Mutex::new(0),
        window: AtomicIsize::new(0),
        settling_since: Mutex::new(None),
        settled: AtomicBool::new(false),
        app_handle: app_handle.clone(),
        auto_submit,
        auto_submit_key,
        preserve_transcript: clipboard_handling == ClipboardHandling::CopyToClipboard,
    });

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let shared_for_pump = shared.clone();
    thread::spawn(move || pump_thread(shared_for_pump, ready_tx));

    // Wait until the transcript is actually published (or the worker reports
    // why it could not) before injecting the chord.
    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("reliable paste worker died before publishing".to_string()),
    }
    info!("[reliable-paste] published transcript (delayed render)");

    // Mark injection *before* sending: enigo holds the chord for ~100ms and a
    // fast target may legitimately read while the chord is still held.
    shared.state.lock().unwrap().injected_at = Some(Instant::now());
    match send_chord(enigo, paste_method) {
        Ok(()) => {
            info!("[reliable-paste] paste chord sent ({paste_method:?})");
        }
        Err(e) => {
            // Keep the transaction alive: the worker restores the clipboard
            // after the short failed-injection timeout.
            shared.state.lock().unwrap().injection_failed = true;
            error!("[reliable-paste] failed to send paste chord: {e}");
        }
    }

    Ok(())
}

#[cfg(test)]
mod lease_tests {
    use super::*;

    #[test]
    fn snapshot_timing_names_only_slow_formats() {
        let mut timing = SnapshotTiming::default();
        timing.record(13, Duration::from_millis(1));
        timing.record(49161, Duration::from_millis(1900));
        assert_eq!(
            timing.summary(|format| format!("f{format}")),
            "open_ms=0 read_ms=1901 formats=2 bytes=0 picture=false slow=[f49161=1900ms]"
        );
    }

    #[test]
    fn render_summary_counts_replacements_without_logging_content() {
        let text = wide("Я 🔒\u{fffd}\u{fffd}");
        assert_eq!(
            render_summary(&text[..text.len() - 1]),
            "utf16_units=6 replacements=2"
        );
    }

    #[test]
    fn windows_pending_state_keeps_lease_until_last_owner_drops() {
        let lease = crate::clipboard::isolated_paste_lease();
        let weak = Arc::downgrade(&lease);
        let pending = Arc::new(WinTxShared {
            _transaction: lease,
            state: Mutex::new(TxState::new()),
            text: String::new(),
            snapshot: Mutex::new(Vec::new()),
            saved_bitmap: Mutex::new(None),
            sequence: Mutex::new(0),
            window: AtomicIsize::new(0),
            settling_since: Mutex::new(None),
            settled: AtomicBool::new(false),
            app_handle: (),
            auto_submit: false,
            auto_submit_key: AutoSubmitKey::Enter,
            preserve_transcript: false,
        });
        let worker = Arc::clone(&pending);
        drop(pending);
        assert!(weak.upgrade().is_some());
        drop(worker);
        assert!(weak.upgrade().is_none());
    }
}
