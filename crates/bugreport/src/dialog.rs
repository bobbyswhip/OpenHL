//! The consent dialog: a native Windows task dialog (it needs no window of ours, so it works when
//! the game window is gone or never opened), "Send" / "Don't send" and a "Don't ask again" box.
//!
//! `TaskDialogIndirect` lives only in Common Controls v6. `openhl.exe` has no manifest asking for
//! it, so the dialog activates v6 itself (an activation context from a small manifest file) and
//! looks the function up at run time; a static import would stop the exe from starting at all.
//! If the task dialog can't be shown, a plain Yes/No message box asks instead (no checkbox).
//!
//! Test hook: `OPENHL_REPORT_ANSWER=send|always|dont|never|none` answers without a dialog
//! (`none` = no dialog could be shown).

/// The dialog's title.
pub const TITLE: &str = "OpenHL";
/// Its text.
pub const TEXT: &str = "OpenHL ran into a problem. Send the error log to the OpenHL team so it can be fixed?";
pub const SEND: &str = "Send";
pub const DONT_SEND: &str = "Don't send";
pub const DONT_ASK: &str = "Don't ask again";
/// The test hook.
pub const ANSWER_ENV: &str = "OPENHL_REPORT_ANSWER";

/// The player's choice; `remember`: "Don't ask again" was ticked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub send: bool,
    pub remember: bool,
}

/// An injected answer: `Some(None)` = "no dialog could be shown"; `None` = not a known value.
pub fn parse_answer(v: &str) -> Option<Option<Answer>> {
    let a = |send, remember| Some(Some(Answer { send, remember }));
    match v.trim() {
        "send" => a(true, false),
        "always" => a(true, true),
        "dont" => a(false, false),
        "never" => a(false, true),
        "none" => Some(None),
        _ => None,
    }
}

/// Asks the player (`parent`: an owner window handle, or 0). Blocks until answered: call it off
/// any UI thread that must keep painting, or as a modal on the window's own thread.
pub fn ask(parent: isize) -> Option<Answer> {
    if let Some(a) = std::env::var(ANSWER_ENV).ok().and_then(|v| parse_answer(&v)) {
        return a;
    }
    #[cfg(windows)]
    {
        win::task_dialog(parent).or_else(|| win::message_box(parent))
    }
    #[cfg(not(windows))]
    {
        let _ = parent;
        None
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::Foundation::{HANDLE, HWND, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::{ACTCTXW, ActivateActCtx, CreateActCtxW, DeactivateActCtx, ReleaseActCtx};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::UI::Controls::{TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_WARNING_ICON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW};

    const ID_SEND: i32 = 100;
    const ID_DONT: i32 = 101;

    const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
</assembly>
"#;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Common Controls v6 for this thread while it lives.
    struct ActCtx {
        handle: HANDLE,
        cookie: usize,
    }

    impl ActCtx {
        fn v6() -> Option<ActCtx> {
            let path = std::env::temp_dir().join("openhl-comctl6.manifest");
            if std::fs::read_to_string(&path).ok().as_deref() != Some(MANIFEST) {
                std::fs::write(&path, MANIFEST).ok()?;
            }
            let source = wide(&path.to_string_lossy());
            let ctx = ACTCTXW { cbSize: size_of::<ACTCTXW>() as u32, lpSource: source.as_ptr(), ..Default::default() };
            // SAFETY: `ctx` and `source` outlive the call; the handle is released in Drop.
            unsafe {
                let handle = CreateActCtxW(&ctx);
                if handle == INVALID_HANDLE_VALUE {
                    return None;
                }
                let mut cookie = 0usize;
                if ActivateActCtx(handle, &mut cookie) == 0 {
                    ReleaseActCtx(handle);
                    return None;
                }
                Some(ActCtx { handle, cookie })
            }
        }
    }

    impl Drop for ActCtx {
        fn drop(&mut self) {
            // SAFETY: activated on this thread in `v6`; deactivated and released once.
            unsafe {
                DeactivateActCtx(0, self.cookie);
                ReleaseActCtx(self.handle);
            }
        }
    }

    type TaskDialogIndirect = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> i32;

    pub fn task_dialog(parent: isize) -> Option<Answer> {
        let _ctx = ActCtx::v6()?;
        let (title, text, send, dont, check) = (wide(TITLE), wide(TEXT), wide(SEND), wide(DONT_SEND), wide(DONT_ASK));
        let buttons = [TASKDIALOG_BUTTON { nButtonID: ID_SEND, pszButtonText: send.as_ptr() }, TASKDIALOG_BUTTON { nButtonID: ID_DONT, pszButtonText: dont.as_ptr() }];
        let comctl = wide("comctl32.dll");
        // SAFETY: comctl32 v6 is loaded under the activation context above; every string and the
        // button array outlive the (modal, blocking) call.
        unsafe {
            let m = LoadLibraryW(comctl.as_ptr());
            if m.is_null() {
                return None;
            }
            let f: TaskDialogIndirect = std::mem::transmute(GetProcAddress(m, c"TaskDialogIndirect".as_ptr().cast())?);
            let cfg = TASKDIALOGCONFIG {
                cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
                hwndParent: parent as HWND,
                dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | if parent != 0 { TDF_POSITION_RELATIVE_TO_WINDOW } else { 0 },
                pszWindowTitle: title.as_ptr(),
                Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: TD_WARNING_ICON },
                pszContent: text.as_ptr(),
                cButtons: buttons.len() as u32,
                pButtons: buttons.as_ptr(),
                nDefaultButton: ID_SEND,
                pszVerificationText: check.as_ptr(),
                ..Default::default()
            };
            let (mut button, mut checked) = (0i32, 0i32);
            if f(&cfg, &mut button, std::ptr::null_mut(), &mut checked) < 0 {
                return None;
            }
            // Closed with Esc or the title-bar X: Don't send, nothing remembered.
            Some(match button {
                ID_SEND => Answer { send: true, remember: checked != 0 },
                ID_DONT => Answer { send: false, remember: checked != 0 },
                _ => Answer { send: false, remember: false },
            })
        }
    }

    pub fn message_box(parent: isize) -> Option<Answer> {
        let (title, text) = (wide(TITLE), wide(TEXT));
        // SAFETY: plain modal message box; the strings outlive it.
        let r = unsafe { MessageBoxW(parent as HWND, text.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND) };
        (r != 0).then_some(Answer { send: r == IDYES, remember: false })
    }
}
