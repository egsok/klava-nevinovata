//! Test support: a private window station with its own clipboard, and an app in
//! it that promises clipboard formats and is slow to produce them.

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::*;

// Declared here so that a test doesn't need another feature of `windows`.
#[link(name = "user32")]
extern "system" {
    fn CreateWindowStationW(name: PCWSTR, flags: u32, access: u32, sa: *const u8) -> isize;
    fn SetProcessWindowStation(station: isize) -> i32;
    fn GetProcessWindowStation() -> isize;
    fn CreateDesktopW(
        name: PCWSTR,
        device: *const u8,
        mode: *const u8,
        flags: u32,
        access: u32,
        sa: *const u8,
    ) -> isize;
    fn SetThreadDesktop(desktop: isize) -> i32;
    fn GetUserObjectInformationW(
        object: isize,
        index: i32,
        info: *mut u16,
        size: u32,
        needed: *mut u32,
    ) -> i32;
}

const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const UOI_NAME: i32 = 2;
const WM_APP_QUIT: u32 = 0x8000;
/// A system class. The paste window's own procedure would link all of Tauri
/// into the tests, which then don't start: they have no app manifest.
const PLAIN_CLASS: PCWSTR = w!("STATIC");

/// One saved clipboard format.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::paste_tx) struct Clip {
    pub(in crate::paste_tx) name: String,
    data: Vec<u8>,
}

impl Clip {
    /// Whether this is `name` with the bytes [`SlowApp`] produces for it.
    pub(in crate::paste_tx) fn is_rendered(&self, name: &str) -> bool {
        self.name == name && self.data.starts_with(&rendered(name))
    }
}

/// Non-trivial bytes that differ per format.
fn rendered(name: &str) -> Vec<u8> {
    name.bytes().cycle().take(10_000).collect()
}

pub(in crate::paste_tx) struct Station {
    desktop: isize,
}

impl Station {
    pub(in crate::paste_tx) fn enter() -> Self {
        unsafe {
            let station =
                CreateWindowStationW(PCWSTR::null(), 0, MAXIMUM_ALLOWED, std::ptr::null());
            assert_ne!(station, 0, "{:?}", std::io::Error::last_os_error());
            assert_ne!(SetProcessWindowStation(station), 0);
            // The interactive station holds the user's clipboard. Never go on
            // while still attached to it.
            let mut name = [0u16; 256];
            let read = GetUserObjectInformationW(
                GetProcessWindowStation(),
                UOI_NAME,
                name.as_mut_ptr(),
                std::mem::size_of_val(&name) as u32,
                &mut 0,
            );
            assert_ne!(read, 0);
            let name = String::from_utf16_lossy(&name);
            let name = name.trim_end_matches('\0');
            println!("window station {name}");
            assert!(!name.is_empty() && !name.eq_ignore_ascii_case("WinSta0"));

            let desktop = CreateDesktopW(
                w!("paste-test"),
                std::ptr::null(),
                std::ptr::null(),
                0,
                MAXIMUM_ALLOWED,
                std::ptr::null(),
            );
            assert_ne!(desktop, 0, "{:?}", std::io::Error::last_os_error());
            assert_ne!(SetThreadDesktop(desktop), 0);
            Self { desktop }
        }
    }

    /// A thread attached to the private desktop.
    pub(in crate::paste_tx) fn spawn<T: Send + 'static>(
        &self,
        run: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        let desktop = self.desktop;
        thread::spawn(move || {
            assert_ne!(unsafe { SetThreadDesktop(desktop) }, 0);
            run()
        })
    }

    /// An app copies text plus `pictures`, all of them only promised. Each
    /// picture takes `delay` to produce.
    pub(in crate::paste_tx) fn copy_picture(&self, pictures: &[&str], delay: Duration) -> SlowApp {
        let formats: Vec<String> = ["text/private"]
            .iter()
            .chain(pictures)
            .map(|name| name.to_string())
            .collect();
        let renders = Arc::new(AtomicUsize::new(0));
        let app_renders = Arc::clone(&renders);
        let (ready, window) = mpsc::channel();
        let thread = self.spawn(move || unsafe {
            run_slow_app(formats, delay, app_renders, ready);
        });
        SlowApp {
            window: window.recv().unwrap(),
            renders,
            thread: Some(thread),
        }
    }

    pub(in crate::paste_tx) fn snapshot(&self) -> (Vec<Clip>, Duration) {
        unsafe {
            let hwnd = message_window(PLAIN_CLASS);
            let shared = shared();
            let started = Instant::now();
            snapshot_clipboard(hwnd, &shared).unwrap();
            let took = started.elapsed();
            let _ = DestroyWindow(hwnd);
            (clips(&shared), took)
        }
    }

    /// Runs the real snapshot, publish and restore, and returns what an app
    /// would then find on the clipboard.
    pub(in crate::paste_tx) fn paste_and_restore(&self) -> Vec<Clip> {
        unsafe {
            let hwnd = message_window(PLAIN_CLASS);
            let shared = shared();
            snapshot_clipboard(hwnd, &shared).unwrap();
            publish_as(hwnd, &shared);
            assert_eq!(restore_snapshot(&shared), Settle::Done);
            let _ = DestroyWindow(hwnd);
        }
        self.snapshot().0
    }

    /// Publishes, lets `meanwhile` run, then restores the way the app does.
    fn paste_then<T>(&self, meanwhile: impl FnOnce() -> T) -> (T, Settle, usize) {
        unsafe {
            let hwnd = message_window(PLAIN_CLASS);
            let shared = shared();
            snapshot_clipboard(hwnd, &shared).unwrap();
            publish_as(hwnd, &shared);
            let kept = meanwhile();
            let mut attempts = 0;
            let outcome = retry_while_busy(|| {
                attempts += 1;
                restore_snapshot(&shared)
            });
            let _ = DestroyWindow(hwnd);
            (kept, outcome, attempts)
        }
    }

    /// Another app has the clipboard open for `held`, without a window, as
    /// Chromium does.
    fn hold_open(&self, held: Duration) -> JoinHandle<()> {
        let (ready, opened) = mpsc::channel();
        let thread = self.spawn(move || unsafe {
            OpenClipboard(None).unwrap();
            ready.send(()).unwrap();
            thread::sleep(held);
            CloseClipboard().unwrap();
        });
        opened.recv().unwrap();
        thread
    }
}

unsafe fn publish_as(hwnd: HWND, shared: &WinTxShared<()>) {
    shared.window.store(hwnd.0 as isize, Ordering::Relaxed);
    *shared.sequence.lock().unwrap() = publish(hwnd).unwrap();
}

fn shared() -> WinTxShared<()> {
    WinTxShared {
        _transaction: crate::clipboard::isolated_paste_lease(),
        state: Mutex::new(TxState::new()),
        text: "dictated".into(),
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
    }
}

fn clips(shared: &WinTxShared<()>) -> Vec<Clip> {
    let formats = shared.snapshot.lock().unwrap();
    formats
        .iter()
        .map(|saved| Clip {
            name: format_name(saved.format),
            data: saved.data.clone(),
        })
        .collect()
}

unsafe fn message_window(class: PCWSTR) -> HWND {
    let hinstance = HINSTANCE(GetModuleHandleW(PCWSTR::null()).unwrap().0);
    CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        class,
        class,
        WINDOW_STYLE::default(),
        0,
        0,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        Some(hinstance),
        None,
    )
    .unwrap()
}

/// The clipboard owner. Quits when dropped.
pub(in crate::paste_tx) struct SlowApp {
    window: isize,
    renders: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl SlowApp {
    /// How many promised formats it had to produce so far.
    pub(in crate::paste_tx) fn renders(&self) -> usize {
        self.renders.load(Ordering::SeqCst)
    }
}

impl Drop for SlowApp {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.window as *mut _)),
                WM_APP_QUIT,
                WPARAM(0),
                LPARAM(0),
            );
        }
        let _ = self.thread.take().unwrap().join();
    }
}

struct SlowAppState {
    delay: Duration,
    renders: Arc<AtomicUsize>,
}

const SLOW_APP_CLASS: PCWSTR = w!("HandySlowClipboardApp");

unsafe fn run_slow_app(
    formats: Vec<String>,
    delay: Duration,
    renders: Arc<AtomicUsize>,
    ready: mpsc::Sender<isize>,
) {
    static ONCE: Once = Once::new();
    let hinstance = HINSTANCE(GetModuleHandleW(PCWSTR::null()).unwrap().0);
    ONCE.call_once(|| {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(slow_app_proc),
            hInstance: hinstance,
            lpszClassName: SLOW_APP_CLASS,
            ..Default::default()
        });
    });
    let hwnd = message_window(SLOW_APP_CLASS);
    let state = SlowAppState { delay, renders };
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, &state as *const _ as isize);

    // Like an app reacting to Ctrl+C: retry while the clipboard is in use.
    while OpenClipboard(Some(hwnd)).is_err() {
        thread::sleep(Duration::from_millis(5));
    }
    EmptyClipboard().unwrap();
    let _ = write_unicode(&wide("caption"));
    for name in &formats {
        let format = RegisterClipboardFormatW(PCWSTR(wide(name).as_ptr()));
        let _ = SetClipboardData(format, None);
    }
    CloseClipboard().unwrap();
    ready.send(hwnd.0 as isize).unwrap();

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        DispatchMessageW(&msg);
    }
}

unsafe extern "system" fn slow_app_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_RENDERFORMAT => {
            let state = &*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SlowAppState);
            let format = wparam.0 as u32;
            let name = format_name(format);
            if name.starts_with("image/") {
                thread::sleep(state.delay);
            }
            state.renders.fetch_add(1, Ordering::SeqCst);
            let data = rendered(&name);
            let hg = GlobalAlloc(GMEM_MOVEABLE, data.len()).unwrap();
            std::ptr::copy_nonoverlapping(data.as_ptr(), GlobalLock(hg) as *mut u8, data.len());
            let _ = GlobalUnlock(hg);
            SetClipboardData(format, Some(HANDLE(hg.0))).unwrap();
            LRESULT(0)
        }
        WM_APP_QUIT => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Moves the whole process to a private window station, so the user's clipboard
/// is never touched. Run it alone with `--ignored --exact`.
#[test]
#[ignore = "moves the test process to a private window station"]
fn the_old_clipboard_survives_a_busy_moment_and_a_newer_copy_wins() {
    let station = Station::enter();
    let app = station.copy_picture(&["image/png"], Duration::ZERO);
    let before = station.snapshot().0;
    drop(app);
    assert!(before.iter().any(|clip| clip.is_rendered("image/png")));

    // Busy at first: a single attempt would lose the picture.
    let (holder, outcome, attempts) =
        station.paste_then(|| station.hold_open(Duration::from_millis(120)));
    holder.join().unwrap();
    println!("restored after {attempts} attempts");
    assert_eq!(outcome, Settle::Done);
    assert!(attempts > 1);
    assert_eq!(station.snapshot().0, before);

    // The user copies something while the transcript is on the clipboard.
    let (newer, outcome, _) =
        station.paste_then(|| station.copy_picture(&["image/webp"], Duration::ZERO));
    assert_eq!(outcome, Settle::Foreign);
    let after = station.snapshot().0;
    assert!(after.iter().any(|clip| clip.is_rendered("image/webp")));
    assert!(!after.iter().any(|clip| clip.name == "image/png"));
    drop(newer);

    // Busy for longer than we try: we give up without touching anything.
    let started = Instant::now();
    let (holder, outcome, _) =
        station.paste_then(|| station.hold_open(RESTORE_BUDGET + Duration::from_millis(300)));
    assert_eq!(outcome, Settle::Busy);
    assert!(started.elapsed() < RESTORE_BUDGET + Duration::from_millis(250));
    holder.join().unwrap();
}
