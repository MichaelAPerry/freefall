//! The tray icon, the floating bar, the consent dialogs and the confirm
//! prompt. Plain Win32: one window (the bar) owns the tray icon, the hotkeys
//! and the timers. The bar is left out of screen capture, so the model never
//! sees it.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::audio::{self, Recorder};
use crate::engine::{self, FromEngine, ToEngine};
use crate::settings::{self, MODELS, MODES, Settings};

const WM_TRAY: u32 = WM_APP + 1;
const WM_ENGINE: u32 = WM_APP + 2;
const WM_START: u32 = WM_APP + 3;

const ID_EDIT: i32 = 100;
const ID_MODE: i32 = 101;
const ID_TALK: i32 = 102;
const ID_STOP: i32 = 103;
const ID_ALLOW: i32 = 104;
const ID_DENY: i32 = 105;
const ID_HIDE: i32 = 106;
const ID_STATUS: i32 = 107;

const MENU_SHOW: usize = 200;
const MENU_MODE: usize = 210; // + index into MODES
const MENU_FULL: usize = 220;
const MENU_APP: usize = 230; // + index into the app list
const MENU_DRIVE: usize = 280;
const MENU_SHARE: usize = 281;
const MENU_MODEL: usize = 290; // + index into MODELS
const MENU_QUIT: usize = 299;

const HK_TALK: i32 = 1;
const HK_BAR: i32 = 2;
const TIMER_TALK: usize = 1;
const TIMER_CONFIRM: usize = 2;
const TIMER_MARK: usize = 3;

const MARK_CLASS: PCWSTR = w!("FreefallMark");

const CLASS: PCWSTR = w!("FreefallBar");

struct App {
    hwnd: HWND,
    edit: HWND,
    mode: HWND,
    talk: HWND,
    stop: HWND,
    allow: HWND,
    deny: HWND,
    hide: HWND,
    status: HWND,
    /// The click-through ring that marks where Freefall acts.
    mark: HWND,
    font: HFONT,
    settings: Settings,
    to_engine: Sender<ToEngine>,
    from_engine: Receiver<FromEngine>,
    answers: Sender<(String, bool)>,
    recorder: Option<Recorder>,
    confirm: Option<(String, String, Instant)>,
    busy: bool,
    connected: bool,
    sharing: bool,
    apps: Vec<String>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` on the app state unless it is in use further up the stack (a
/// dialog's message loop re-entering the window procedure).
fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

/// `%APPDATA%\Freefall\app.json`; `FREEFALL_APP_SETTINGS` points elsewhere (tests).
fn settings_path() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("FREEFALL_APP_SETTINGS") {
        return p.into();
    }
    let base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    base.join("Freefall").join("app.json")
}

fn load_settings() -> Settings {
    Settings::parse(&std::fs::read_to_string(settings_path()).unwrap_or_default())
}

fn save_settings(s: &Settings) {
    let p = settings_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, s.to_json());
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_text(h: HWND, s: &str) {
    let w = wide(s);
    // SAFETY: a valid window and a NUL-terminated string that outlives the call.
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
    }
}

fn text_of(h: HWND) -> String {
    // SAFETY: the buffer is as long as we say.
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn show(h: HWND, on: bool) {
    // SAFETY: plain window calls.
    unsafe {
        let _ = ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
    }
}

fn enable(h: HWND, on: bool) {
    // SAFETY: plain window calls.
    unsafe {
        let _ = EnableWindow(h, on);
    }
}

fn ask(owner: HWND, text: &str) -> bool {
    let t = wide(text);
    // SAFETY: a modal message box; strings outlive the call.
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(t.as_ptr()),
            w!("Freefall"),
            MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND,
        ) == IDYES
    }
}

fn tell(owner: HWND, text: &str) {
    let t = wide(text);
    // SAFETY: as above.
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(t.as_ptr()),
            w!("Freefall"),
            MB_OK | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
        );
    }
}

/// A message box with no owner, for errors before the bar exists.
pub fn error_box(text: &str) {
    tell(HWND::default(), text);
}

pub fn run() {
    // One Freefall at a time: a second start shows the running bar.
    // SAFETY: plain Win32 calls with valid arguments.
    unsafe {
        let _mutex = CreateMutexW(None, true, w!("Local\\FreefallApp"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
                let _ = ShowWindow(h, SW_SHOW);
                let _ = SetForegroundWindow(h);
            }
            return;
        }
        run_app();
    }
}

unsafe fn run_app() {
    let (to_tx, to_rx) = channel();
    let (from_tx, from_rx) = channel();
    let (ans_tx, ans_rx) = channel();
    let bar = Arc::new(AtomicIsize::new(0));
    let target = bar.clone();
    let notify: engine::Notify = Arc::new(move |ev| {
        let _ = from_tx.send(ev);
        let h = target.load(Ordering::SeqCst);
        if h != 0 {
            // SAFETY: posting to our own window; a closed window just drops it.
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_ENGINE, WPARAM(0), LPARAM(0));
            }
        }
    });
    let engine = std::thread::Builder::new()
        .name("freefall-session".into())
        .spawn(move || engine::run(to_rx, ans_rx, notify))
        .expect("session thread");
    // The engine sets per-monitor DPI awareness first; wait for it.
    match from_rx.recv() {
        Ok(FromEngine::Ready) => {}
        Ok(FromEngine::Status(s)) => {
            tell(HWND::default(), &s);
            return;
        }
        _ => return,
    }

    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("Freefall"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            680,
            72,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("the Freefall bar");
        let child = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, id: i32| {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                text,
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(id as usize as *mut _)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
        };
        // Screen readers name an unlabeled edit or combo box after the label
        // created just before it: hidden labels, as the bar shows none.
        let label = |text| child(w!("STATIC"), text, WINDOW_STYLE(0), -1);
        let mode_label = label(w!("Mode"));
        let mode = child(
            w!("COMBOBOX"),
            PCWSTR::null(),
            WINDOW_STYLE((CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0 | WS_VSCROLL.0),
            ID_MODE,
        );
        let edit_label = label(w!("Request"));
        let edit = child(
            w!("EDIT"),
            PCWSTR::null(),
            WINDOW_STYLE(WS_TABSTOP.0 | WS_BORDER.0 | (ES_AUTOHSCROLL as u32)),
            ID_EDIT,
        );
        let button = |text, id| {
            child(
                w!("BUTTON"),
                text,
                WINDOW_STYLE(WS_TABSTOP.0 | BS_PUSHBUTTON as u32),
                id,
            )
        };
        let talk = button(w!("Talk"), ID_TALK);
        let stop = button(w!("Stop"), ID_STOP);
        let hide = button(w!("Hide"), ID_HIDE);
        let allow = button(w!("Allow"), ID_ALLOW);
        let deny = button(w!("Deny"), ID_DENY);
        let status = child(
            w!("STATIC"),
            w!("Starting…"),
            // SS_LEFTNOWORDWRAP | SS_NOPREFIX | SS_ENDELLIPSIS
            WINDOW_STYLE(0x000C | 0x0080 | 0x4000),
            ID_STATUS,
        );
        show(mode_label, false);
        show(edit_label, false);
        show(allow, false);
        show(deny, false);
        enable(stop, false);
        for (_, label) in MODES {
            let l = wide(label);
            SendMessageW(mode, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(l.as_ptr() as isize)));
        }
        let cue = wide("Ask Freefall to do something, then press Enter");
        SendMessageW(
            edit,
            0x1501, /* EM_SETCUEBANNER */
            Some(WPARAM(1)),
            Some(LPARAM(cue.as_ptr() as isize)),
        );
        // The model never sees the bar. FREEFALL_APP_SHOW_IN_CAPTURE=1 keeps it
        // visible to screenshots, for checking the bar itself.
        if std::env::var_os("FREEFALL_APP_SHOW_IN_CAPTURE").is_none() {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &round as *const _ as *const _,
            size_of_val(&round) as u32,
        );

        let mark_class = WNDCLASSW {
            lpfnWndProc: Some(mark_proc),
            hInstance: hinst,
            lpszClassName: MARK_CLASS,
            ..Default::default()
        };
        RegisterClassW(&mark_class);
        let mark = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            MARK_CLASS,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        if std::env::var_os("FREEFALL_APP_SHOW_IN_CAPTURE").is_none() {
            let _ = SetWindowDisplayAffinity(mark, WDA_EXCLUDEFROMCAPTURE);
        }

        let settings = load_settings();
        let app = App {
            hwnd,
            edit,
            mode,
            talk,
            stop,
            allow,
            deny,
            hide,
            status,
            mark,
            font: HFONT::default(),
            settings,
            to_engine: to_tx,
            from_engine: from_rx,
            answers: ans_tx,
            recorder: None,
            confirm: None,
            busy: false,
            connected: false,
            sharing: false,
            apps: Vec::new(),
        };
        APP.with(|a| *a.borrow_mut() = Some(app));
        with(|a| {
            select_mode(a);
            layout(a, true);
        });
        bar.store(hwnd.0 as isize, Ordering::SeqCst);

        let mut nid = tray_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        let dpi = GetDpiForWindow(hwnd);
        let small = crate::icon::make(GetSystemMetricsForDpi(SM_CXSMICON, dpi));
        let big = crate::icon::make(GetSystemMetricsForDpi(SM_CXICON, dpi));
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(small.0 as isize)),
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(big.0 as isize)),
        );
        nid.hIcon = small;
        copy_tip(&mut nid, "Freefall");
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let _ = RegisterHotKey(
            Some(hwnd),
            HK_TALK,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_SPACE.0 as u32,
        );
        let _ = RegisterHotKey(Some(hwnd), HK_BAR, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'F' as u32);

        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = PostMessageW(Some(hwnd), WM_START, WPARAM(0), LPARAM(0));
        let _ = PostMessageW(Some(hwnd), WM_ENGINE, WPARAM(0), LPARAM(0));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize {
                let submitted = with(|a| {
                    if msg.hwnd == a.edit {
                        submit(a);
                        true
                    } else {
                        false
                    }
                });
                if submitted == Some(true) {
                    continue;
                }
            }
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
        with(|a| {
            a.recorder = None;
            let _ = a.to_engine.send(ToEngine::Quit);
        });
        let _ = engine.join();
    }
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn copy_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    let w: Vec<u16> = tip.encode_utf16().take(nid.szTip.len() - 1).collect();
    nid.szTip = [0; 128];
    nid.szTip[..w.len()].copy_from_slice(&w);
}

fn set_tip(hwnd: HWND, tip: &str) {
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_TIP;
    copy_tip(&mut nid, tip);
    // SAFETY: updates our own icon.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// Place the controls for the window's DPI; `place` also moves the bar to
/// the bottom middle of the primary work area.
fn layout(a: &mut App, place: bool) {
    // SAFETY: plain window calls on our own windows.
    unsafe {
        let dpi = GetDpiForWindow(a.hwnd).max(96) as i32;
        let px = |v: i32| v * dpi / 96;
        let (w, h) = (px(680), px(72));
        if place {
            let mut work = RECT::default();
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut _ as *mut _),
                Default::default(),
            );
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.bottom - h - px(16);
            let _ = SetWindowPos(a.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        }
        if !a.font.is_invalid() {
            let _ = DeleteObject(a.font.into());
        }
        a.font = CreateFontW(
            -px(15),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        );
        let (pad, row, gap) = (px(10), px(28), px(6));
        let button = px(64);
        let mode_w = px(112);
        let edit_x = pad + mode_w + gap;
        let edit_w = w - edit_x - 3 * (button + gap) - pad + gap;
        let place_at = |h: HWND, x: i32, y: i32, cw: i32, ch: i32| {
            let _ = MoveWindow(h, x, y, cw, ch, true);
            SendMessageW(h, WM_SETFONT, Some(WPARAM(a.font.0 as usize)), Some(LPARAM(1)));
        };
        place_at(a.mode, pad, pad, mode_w, px(200));
        place_at(a.edit, edit_x, pad, edit_w, row);
        let mut x = edit_x + edit_w + gap;
        for b in [a.talk, a.stop, a.hide] {
            place_at(b, x, pad, button, row);
            x += button + gap;
        }
        let y2 = pad + row + px(4);
        place_at(
            a.status,
            pad + px(2),
            y2 + px(4),
            w - 2 * pad - 2 * (button + gap),
            px(20),
        );
        place_at(a.allow, w - pad - 2 * button - gap, y2, button, px(24));
        place_at(a.deny, w - pad - button, y2, button, px(24));
    }
}

fn select_mode(a: &App) {
    let i = MODES.iter().position(|(m, _)| *m == a.settings.mode).unwrap_or(0);
    // SAFETY: a combo box message.
    unsafe {
        SendMessageW(a.mode, CB_SETCURSEL, Some(WPARAM(i)), Some(LPARAM(0)));
    }
}

fn set_status(a: &App, s: &str) {
    set_text(a.status, s);
    set_tip(a.hwnd, &format!("Freefall: {s}"));
}

/// Ask once per company, then connect.
fn start_sharing(hwnd: HWND) {
    // None: the state is busy (retry later); Some(None): nothing to ask.
    let Some(pending) = with(|a| {
        a.settings
            .needs_disclosure()
            .map(|c| (c.to_string(), settings::disclosure_text(c, &a.settings)))
    }) else {
        return;
    };
    if let Some((company, text)) = pending {
        if !ask(hwnd, &text) {
            with(|a| {
                a.sharing = false;
                set_status(
                    a,
                    "Not sharing anything. Choose Start sharing in the tray menu when you are ready.",
                );
            });
            return;
        }
        with(|a| {
            a.settings.shared_with.push(company);
            save_settings(&a.settings);
        });
    }
    with(|a| {
        a.sharing = true;
        let _ = a.to_engine.send(ToEngine::Connect(a.settings.clone()));
    });
}

fn reconnect(a: &mut App) {
    save_settings(&a.settings);
    if a.sharing {
        let _ = a.to_engine.send(ToEngine::Connect(a.settings.clone()));
    }
}

fn submit(a: &mut App) {
    let text = text_of(a.edit).trim().to_string();
    if text.is_empty() {
        return;
    }
    if !a.connected {
        set_status(a, "Not connected to the brain yet.");
        return;
    }
    set_text(a.edit, "");
    set_status(a, &format!("Working on: {text}"));
    let _ = a.to_engine.send(ToEngine::Task(text));
}

fn talk_start(a: &mut App) {
    if a.recorder.is_some() || !a.connected {
        if !a.connected {
            set_status(a, "Not connected to the brain yet.");
        }
        return;
    }
    let to = a.to_engine.clone();
    match audio::start(move |pcm| {
        let _ = to.send(ToEngine::Audio(pcm));
    }) {
        Ok(r) => {
            a.recorder = Some(r);
            set_text(a.talk, "Send");
            set_status(a, "Listening…");
        }
        Err(e) => set_status(a, &e),
    }
}

fn talk_end(a: &mut App) {
    let Some(r) = a.recorder.take() else { return };
    set_text(a.talk, "Talk");
    match r.finish() {
        Ok(bytes) if bytes >= audio::CHUNK_BYTES * 3 => {
            set_status(a, "Heard you; working on it…");
            let _ = a.to_engine.send(ToEngine::AudioEnd);
        }
        Ok(_) => {
            // Under 0.3 s: a tap, not speech. The brain drops the audio at the next end.
            let _ = a.to_engine.send(ToEngine::AudioEnd);
            set_status(a, "That was too short to hear anything.");
        }
        Err(e) => set_status(a, &e),
    }
}

fn confirm_show(a: &mut App, on: bool) {
    show(a.allow, on);
    show(a.deny, on);
    if on {
        // SAFETY: plain window calls.
        unsafe {
            let _ = ShowWindow(a.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(a.hwnd), TIMER_CONFIRM, 500, None);
            let _ = MessageBeep(MB_ICONQUESTION);
        }
        confirm_tick(a);
    } else {
        // SAFETY: as above.
        unsafe {
            let _ = KillTimer(Some(a.hwnd), TIMER_CONFIRM);
        }
    }
}

fn confirm_tick(a: &App) {
    if let Some((_, summary, deadline)) = &a.confirm {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs();
        set_text(a.status, &format!("Allow this? {summary} ({left} s)"));
    }
}

fn answer(a: &mut App, ok: bool) {
    if let Some((id, summary, _)) = a.confirm.take() {
        let _ = a.answers.send((id, ok));
        confirm_show(a, false);
        set_status(a, &format!("{}: {summary}", if ok { "Allowed" } else { "Denied" }));
    }
}

fn engine_events(a: &mut App) {
    while let Ok(ev) = a.from_engine.try_recv() {
        match ev {
            FromEngine::Ready => {}
            FromEngine::Status(s) => {
                if a.confirm.is_none() {
                    set_status(a, &s);
                }
            }
            FromEngine::Busy(b) => {
                a.busy = b;
                enable(a.stop, b);
            }
            FromEngine::Connected(c) => {
                a.connected = c;
                if !c {
                    a.recorder = None;
                    set_text(a.talk, "Talk");
                }
            }
            FromEngine::Confirm { id, summary, seconds } => {
                a.confirm = Some((id, summary, Instant::now() + std::time::Duration::from_secs(seconds)));
                confirm_show(a, true);
            }
            FromEngine::Action { x, y, line } => {
                show_mark(a, x, y);
                if a.confirm.is_none() {
                    set_text(a.status, &line);
                }
            }
            FromEngine::ConfirmDone => {
                if a.confirm.take().is_some() {
                    confirm_show(a, false);
                    set_status(a, "No answer in time, so it was not done.");
                }
            }
        }
    }
}

/// Flash the ring centred on a global point (physical pixels: the process is
/// per-monitor DPI aware) for about a second.
fn show_mark(a: &App, x: f64, y: f64) {
    // SAFETY: a DIB section of size*size pixels filled from `ring`, selected
    // into a memory DC for UpdateLayeredWindow, then freed.
    unsafe {
        let dpi = GetDpiForWindow(a.hwnd).max(96) as i32;
        let size = 44 * dpi / 96;
        let px = crate::mark::ring(size as usize);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(px.as_ptr() as *const u8, bits as *mut u8, px.len() * 4);
            let old = SelectObject(mem, bmp.into());
            let at = POINT {
                x: x.round() as i32 - size / 2,
                y: y.round() as i32 - size / 2,
            };
            let dim = SIZE { cx: size, cy: size };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                a.mark,
                Some(screen),
                Some(&at),
                Some(&dim),
                Some(mem),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = SetWindowPos(
                a.mark,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(a.mark, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(a.hwnd), TIMER_MARK, 1000, None);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

/// The running apps with a window on screen, by executable name.
fn running_apps() -> Vec<String> {
    let mut names: Vec<String> = freefall_windows::win::probe::windows()
        .into_iter()
        .filter(|(_, w)| w.on_screen)
        .filter_map(|(_, w)| freefall_windows::win::probe::image_path(w.owner.pid))
        .filter_map(|p| {
            std::path::Path::new(&p)
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
        })
        .filter(|n| !n.starts_with("freefall") && n != "applicationframehost")
        .collect();
    names.sort();
    names.dedup();
    names.truncate(30);
    names
}

fn tray_menu(hwnd: HWND) {
    let Some((settings, sharing, apps)) = with(|a| {
        a.apps = running_apps();
        (a.settings.clone(), a.sharing, a.apps.clone())
    }) else {
        return;
    };
    // SAFETY: menus built, shown and destroyed here.
    let chosen = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let item = |m: HMENU, id: usize, text: &str, checked: bool| {
            let t = wide(text);
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(m, flags, id, PCWSTR(t.as_ptr()));
        };
        item(menu, MENU_SHOW, "Show the bar", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let modes = CreatePopupMenu().unwrap_or_default();
        for (i, (m, label)) in MODES.iter().enumerate() {
            item(modes, MENU_MODE + i, label, settings.mode == *m);
        }
        let _ = AppendMenuW(menu, MF_POPUP, modes.0 as usize, w!("Mode"));
        let models = CreatePopupMenu().unwrap_or_default();
        for (i, (p, label)) in MODELS.iter().enumerate() {
            item(models, MENU_MODEL + i, label, settings.brain.provider == *p);
        }
        let _ = AppendMenuW(menu, MF_POPUP, models.0 as usize, w!("Model"));
        let share = CreatePopupMenu().unwrap_or_default();
        item(share, MENU_FULL, "Whole screen", settings.private_app.is_none());
        let _ = AppendMenuW(share, MF_SEPARATOR, 0, PCWSTR::null());
        for (i, app) in apps.iter().enumerate() {
            item(
                share,
                MENU_APP + i,
                &format!("Only {app}"),
                settings.private_app.as_deref() == Some(app),
            );
        }
        let _ = AppendMenuW(menu, MF_POPUP, share.0 as usize, w!("What Freefall sees"));
        item(
            menu,
            MENU_DRIVE,
            "Allow drive mode (mouse and keyboard)",
            settings.drive_consent,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(
            menu,
            MENU_SHARE,
            if sharing { "Stop sharing" } else { "Start sharing" },
            false,
        );
        item(menu, MENU_QUIT, "Quit Freefall", false);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        id.0 as usize
    };
    menu_command(hwnd, chosen);
}

fn menu_command(hwnd: HWND, id: usize) {
    match id {
        0 => {}
        MENU_SHOW => show_bar(hwnd),
        MENU_QUIT => {
            // SAFETY: ends our own message loop.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        MENU_SHARE => {
            let sharing = with(|a| a.sharing).unwrap_or(false);
            if sharing {
                with(|a| {
                    a.sharing = false;
                    let _ = a.to_engine.send(ToEngine::Disconnect);
                });
            } else {
                start_sharing(hwnd);
            }
        }
        MENU_DRIVE => {
            let allowed = with(|a| a.settings.drive_consent).unwrap_or(false);
            if allowed {
                with(|a| {
                    a.settings.drive_consent = false;
                    reconnect(a);
                });
            } else {
                choose_mode(hwnd, "drive");
            }
        }
        MENU_FULL => {
            with(|a| {
                a.settings.private_app = None;
                reconnect(a);
            });
        }
        i if (MENU_MODE..MENU_MODE + MODES.len()).contains(&i) => choose_mode(hwnd, MODES[i - MENU_MODE].0),
        i if (MENU_MODEL..MENU_MODEL + MODELS.len()).contains(&i) => {
            let sharing = with(|a| {
                a.settings.brain.provider = MODELS[i - MENU_MODEL].0.to_string();
                save_settings(&a.settings);
                a.sharing
            });
            // A cloud model is disclosed first; start_sharing asks if needed.
            if sharing == Some(true) {
                start_sharing(hwnd);
            }
        }
        i if (MENU_APP..MENU_DRIVE).contains(&i) => {
            with(|a| {
                if let Some(app) = a.apps.get(i - MENU_APP).cloned() {
                    a.settings.private_app = Some(app);
                    reconnect(a);
                }
            });
        }
        _ => {}
    }
}

const DRIVE_CONSENT: &str = "Drive mode lets Freefall move your mouse pointer and type with your keyboard, \
     as you would.\n\nMoving the mouse or typing yourself takes control back at once, and pressing Esc twice \
     stops everything. Sending, deleting, buying and signing in still ask you first.\n\nAllow drive mode?";

fn choose_mode(hwnd: HWND, mode: &str) {
    if mode == "drive" && !with(|a| a.settings.drive_consent).unwrap_or(false) {
        if !ask(hwnd, DRIVE_CONSENT) {
            with(|a| select_mode(a));
            return;
        }
        with(|a| a.settings.drive_consent = true);
    }
    with(|a| {
        a.settings.mode = mode.to_string();
        select_mode(a);
        reconnect(a);
    });
}

fn show_bar(hwnd: HWND) {
    // SAFETY: plain window calls.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        with(|a| {
            let _ = SetFocus(Some(a.edit));
        });
    }
}

extern "system" fn mark_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the default procedure for our own ring window.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the window procedure of our own window class.
    unsafe {
        match msg {
            WM_START => {
                start_sharing(hwnd);
                LRESULT(0)
            }
            WM_ENGINE => {
                if with(engine_events).is_none() {
                    // In use by a dialog further up: try again shortly.
                    let _ = PostMessageW(Some(hwnd), WM_ENGINE, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_TRAY => {
                match (lp.0 as u32) & 0xFFFF {
                    WM_LBUTTONUP => {
                        if IsWindowVisible(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        } else {
                            show_bar(hwnd);
                        }
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HK_TALK => {
                        with(talk_start);
                        let _ = SetTimer(Some(hwnd), TIMER_TALK, 40, None);
                    }
                    HK_BAR => show_bar(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                match wp.0 {
                    // Push to talk by keyboard: send when Space is let go.
                    TIMER_TALK if GetAsyncKeyState(VK_SPACE.0 as i32) >= 0 => {
                        let _ = KillTimer(Some(hwnd), TIMER_TALK);
                        with(talk_end);
                    }
                    TIMER_MARK => {
                        let _ = KillTimer(Some(hwnd), TIMER_MARK);
                        with(|a| show(a.mark, false));
                    }
                    TIMER_CONFIRM => {
                        with(|a| confirm_tick(a));
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as i32;
                let code = ((wp.0 >> 16) & 0xFFFF) as u32;
                match id {
                    ID_TALK => {
                        with(|a| {
                            if a.recorder.is_some() {
                                talk_end(a)
                            } else {
                                talk_start(a)
                            }
                        });
                    }
                    ID_STOP => {
                        with(|a| {
                            if a.confirm.is_some() {
                                answer(a, false);
                            }
                            let _ = a.to_engine.send(ToEngine::Stop);
                        });
                    }
                    ID_ALLOW => {
                        with(|a| answer(a, true));
                    }
                    ID_DENY => {
                        with(|a| answer(a, false));
                    }
                    ID_HIDE => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    // Tray menu commands, also when posted (accelerators, tests).
                    i if i as usize >= MENU_SHOW && code == 0 => menu_command(hwnd, i as usize),
                    ID_MODE if code == CBN_SELCHANGE => {
                        let i = with(|a| SendMessageW(a.mode, CB_GETCURSEL, None, None).0).unwrap_or(0);
                        if let Some((m, _)) = MODES.get(i.max(0) as usize) {
                            choose_mode(hwnd, m);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                // Drag the bar by any spot that is not a control.
                let hit = DefWindowProcW(hwnd, msg, wp, lp);
                if hit.0 == HTCLIENT as isize {
                    LRESULT(HTCAPTION as isize)
                } else {
                    hit
                }
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                with(|a| layout(a, false));
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                // Labels and buttons on the bar's own background.
                let dc = HDC(wp.0 as *mut _);
                SetBkMode(dc, TRANSPARENT);
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
            WM_ACTIVATE if (wp.0 & 0xFFFF) != 0 => {
                // Activating the bar puts the cursor in the request box.
                with(|a| {
                    let _ = SetFocus(Some(a.edit));
                });
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = ShowWindow(hwnd, SW_HIDE);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
