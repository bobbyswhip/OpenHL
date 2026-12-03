//! The window: the name, one line, a progress bar, one button. Plain Win32 (no runtime to
//! install); the work runs on a thread that posts `WM_APP` whenever the shown state changes.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, CreateFontIndirectW, FW_SEMIBOLD, GetSysColorBrush, HDC, HFONT, SetBkMode, SetTextColor, TRANSPARENT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, PBM_SETPOS, PBM_SETRANGE32, PBS_SMOOTH, PROGRESS_CLASSW};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::{self, Check, Options};
use crate::http::WinHttp;
use crate::install::{Step, say_of};
use crate::platform;
use crate::release::Manifest;

pub enum Mode {
    /// `auto`: start at once (the game's "Update OpenHL").
    Install { auto: bool },
    Uninstall,
}

/// What the button does next.
#[derive(Clone)]
enum Next {
    Nothing,
    Install(Manifest),
    Recheck,
    Uninstall,
    PlayAnyway(String),
    Close,
}

struct Shown {
    line: String,
    action: &'static str,
    enabled: bool,
    /// 0..=1000, `None`: hidden.
    bar: Option<u32>,
    next: Next,
    close: bool,
}

struct Ui {
    opts: Options,
    auto: bool,
    shown: Mutex<Shown>,
    hwnd: AtomicIsize,
    line: AtomicIsize,
    bar: AtomicIsize,
    button: AtomicIsize,
}

static UI: OnceLock<Ui> = OnceLock::new();
const ID_BUTTON: i32 = 1; // IDOK: Enter presses it.
const WM_REFRESH: u32 = WM_APP + 1;

fn ui() -> &'static Ui {
    UI.get().expect("ui")
}

/// Changes what is shown (from any thread).
fn set(f: impl FnOnce(&mut Shown)) {
    let u = ui();
    f(&mut u.shown.lock().unwrap());
    let h = HWND(u.hwnd.load(Ordering::Relaxed) as *mut _);
    if !h.0.is_null() {
        // SAFETY: posting to our own window; harmless if it is gone.
        unsafe {
            let _ = PostMessageW(Some(h), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

fn fail(e: anyhow::Error, next: Next) {
    app::log(&format!("error: {e:#}"));
    // Offered as an error report unless it is the player's situation (no network, a full disk, ...).
    let kind = if matches!(next, Next::PlayAnyway(_)) { bugreport::Kind::Launch } else { bugreport::Kind::Install };
    crate::report::offer(&e, kind, ui().hwnd.load(Ordering::Relaxed));
    set(|s| {
        s.line = say_of(&e).0.to_owned();
        s.action = "Try again";
        s.enabled = true;
        s.bar = None;
        s.next = next;
    });
}

fn working(line: &str) {
    set(|s| {
        s.line = line.to_owned();
        s.enabled = false;
        s.bar = Some(0);
        s.next = Next::Nothing;
    });
}

fn start_check() {
    set(|s| {
        s.line.clear();
        s.enabled = false;
        s.bar = None;
        s.next = Next::Nothing;
    });
    std::thread::spawn(|| match app::check(&ui().opts, &WinHttp) {
        Ok(c) => {
            let auto = ui().auto;
            ready(&c);
            if auto {
                start_install(c.manifest);
            }
        }
        Err(e) => fail(e, Next::Recheck),
    });
}

fn ready(c: &Check) {
    let line = match &c.installed {
        Some(v) if *v != c.manifest.version => format!("{v} → {}", c.manifest.version),
        _ => c.manifest.version.clone(),
    };
    let (action, m) = (c.action(), c.manifest.clone());
    set(|s| {
        s.line = line;
        s.action = action;
        s.enabled = true;
        s.next = Next::Install(m);
    });
}

fn start_install(m: Manifest) {
    working("");
    std::thread::spawn(move || {
        let mut last = (u32::MAX, Step::Checking);
        let mut progress = |step: Step, done: u64, total: u64| {
            let permille = if total == 0 { 0 } else { (done.saturating_mul(1000) / total).min(1000) as u32 };
            if (permille, step) != last {
                last = (permille, step);
                set(|s| {
                    s.line = match step {
                        Step::Checking => "Checking",
                        Step::Downloading => "Downloading",
                        Step::Installing => "Installing",
                    }
                    .to_owned();
                    s.bar = Some(permille);
                });
            }
        };
        let o = &ui().opts;
        match app::install(o, &WinHttp, &m, &mut progress) {
            Ok(done) => {
                app::log(&format!("installed {} in {}", m.version, o.dir.display()));
                if done.hl_found {
                    if o.launch && let Err(e) = platform::launch(&o.dir, &m.launch) {
                        return fail(e, Next::PlayAnyway(m.launch.clone()));
                    }
                    set(|s| s.close = true);
                } else {
                    set(|s| {
                        s.line = "Hogwarts Legacy isn't installed.".into();
                        s.action = "Play";
                        s.enabled = true;
                        s.bar = None;
                        s.next = Next::PlayAnyway(m.launch.clone());
                    });
                }
            }
            Err(e) => fail(e, Next::Install(m)),
        }
    });
}

fn start_uninstall() {
    working("");
    set(|s| s.bar = None);
    std::thread::spawn(|| match app::uninstall(&ui().opts) {
        Ok(()) => {
            app::log("uninstalled");
            set(|s| {
                s.line = "Uninstalled.".into();
                s.action = "Close";
                s.enabled = true;
                s.next = Next::Close;
            });
        }
        Err(e) => fail(e, Next::Uninstall),
    });
}

fn press() {
    let next = std::mem::replace(&mut ui().shown.lock().unwrap().next, Next::Nothing);
    match next {
        Next::Nothing => {}
        Next::Install(m) => start_install(m),
        Next::Recheck => start_check(),
        Next::Uninstall => start_uninstall(),
        Next::PlayAnyway(launch) => {
            let o = &ui().opts;
            if o.launch {
                let _ = platform::launch(&o.dir, &launch);
            }
            set(|s| s.close = true);
        }
        Next::Close => set(|s| s.close = true),
    }
}

/// Shows the window and runs until it closes. Returns the exit code.
pub fn run(opts: Options, mode: Mode) -> i32 {
    let (auto, uninstalling) = match mode {
        Mode::Install { auto } => (auto, false),
        Mode::Uninstall => (false, true),
    };
    let installed = app::installed_version(&opts.dir);
    let shown = Shown {
        line: if uninstalling { installed.clone().unwrap_or_default() } else { String::new() },
        action: if uninstalling { "Uninstall" } else if installed.is_some() { "Update" } else { "Install" },
        enabled: uninstalling,
        bar: None,
        next: if uninstalling { Next::Uninstall } else { Next::Nothing },
        close: false,
    };
    let _ = UI.set(Ui { opts, auto, shown: Mutex::new(shown), hwnd: AtomicIsize::new(0), line: AtomicIsize::new(0), bar: AtomicIsize::new(0), button: AtomicIsize::new(0) });
    // SAFETY: single-threaded window creation and the message loop; handles live as long as the window.
    unsafe {
        if create_window().is_err() {
            return 1;
        }
        if !uninstalling {
            start_check();
        }
        let mut msg = MSG::default();
        let hwnd = HWND(ui().hwnd.load(Ordering::Relaxed) as *mut _);
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    0
}

unsafe fn create_window() -> windows::core::Result<()> {
    unsafe {
        let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES });
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let icon = LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default();
        let class = w!("OpenHLSetup");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: class,
            ..Default::default()
        });
        let scale = GetDpiForSystem() as f32 / 96.0;
        let px = |v: i32| (v as f32 * scale).round() as i32;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut r = RECT { left: 0, top: 0, right: px(400), bottom: px(164) };
        AdjustWindowRectEx(&mut r, style, false, WS_EX_CONTROLPARENT)?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let hwnd = CreateWindowExW(WS_EX_CONTROLPARENT, class, w!("OpenHL"), style, (sw - w) / 2, (sh - h) / 2, w, h, None, None, Some(instance), None)?;
        let u = ui();
        u.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);

        let mut ncm = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, Some((&mut ncm as *mut NONCLIENTMETRICSW).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let body = CreateFontIndirectW(&ncm.lfMessageFont);
        let mut big = ncm.lfMessageFont;
        big.lfHeight = (big.lfHeight as f32 * 2.0).round() as i32;
        big.lfWeight = FW_SEMIBOLD.0 as i32;
        let title_font = CreateFontIndirectW(&big);

        let child = |class: PCWSTR, text: &str, style: u32, x: i32, y: i32, cw: i32, ch: i32, id: i32, font: HFONT| -> windows::core::Result<HWND> {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                px(x),
                px(y),
                px(cw),
                px(ch),
                Some(hwnd),
                Some(HMENU(id as isize as *mut _)),
                Some(instance),
                None,
            )?;
            SendMessageW(c, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            Ok(c)
        };
        const SS_NOPREFIX: u32 = 0x80;
        const SS_ENDELLIPSIS: u32 = 0x4000;
        child(w!("STATIC"), "OpenHL", SS_NOPREFIX, 24, 20, 352, 40, 10, title_font)?;
        let line = child(w!("STATIC"), "", SS_NOPREFIX | SS_ENDELLIPSIS, 24, 66, 352, 20, 11, body)?;
        let bar = child(PROGRESS_CLASSW, "", PBS_SMOOTH, 24, 96, 352, 6, 12, body)?;
        let button = child(w!("BUTTON"), "", WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32, 264, 116, 112, 32, ID_BUTTON, body)?;
        SendMessageW(bar, PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(1000)));
        u.line.store(line.0 as isize, Ordering::Relaxed);
        u.bar.store(bar.0 as isize, Ordering::Relaxed);
        u.button.store(button.0 as isize, Ordering::Relaxed);
        refresh();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(button));
        Ok(())
    }
}

/// Puts [`Shown`] on screen (UI thread).
fn refresh() {
    let u = ui();
    let h = |a: &AtomicIsize| HWND(a.load(Ordering::Relaxed) as *mut _);
    let s = {
        let s = u.shown.lock().unwrap();
        (s.close, s.line.clone(), s.action, s.enabled, s.bar)
    };
    let (close, line, action, enabled, bar) = s;
    // SAFETY: our own child windows, on the UI thread.
    unsafe {
        if close {
            let _ = DestroyWindow(h(&u.hwnd));
            return;
        }
        let _ = SetWindowTextW(h(&u.line), &HSTRING::from(line.as_str()));
        let _ = SetWindowTextW(h(&u.button), &HSTRING::from(action));
        let _ = EnableWindow(h(&u.button), enabled);
        match bar {
            Some(v) => {
                SendMessageW(h(&u.bar), PBM_SETPOS, Some(WPARAM(v as usize)), None);
                let _ = ShowWindow(h(&u.bar), SW_SHOW);
            }
            None => {
                let _ = ShowWindow(h(&u.bar), SW_HIDE);
            }
        }
        if enabled {
            let _ = SetFocus(Some(h(&u.button)));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure.
    unsafe {
        match msg {
            WM_REFRESH => {
                refresh();
                LRESULT(0)
            }
            WM_COMMAND if (wparam.0 & 0xffff) as i32 == ID_BUTTON && ((wparam.0 >> 16) & 0xffff) as u32 == BN_CLICKED => {
                if ui().shown.lock().unwrap().enabled {
                    press();
                }
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wparam.0 as *mut _);
                SetBkMode(hdc, TRANSPARENT);
                let line = lparam.0 == ui().line.load(Ordering::Relaxed);
                SetTextColor(hdc, if line { COLORREF(0x0066_6666) } else { COLORREF(0x0020_2020) });
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
