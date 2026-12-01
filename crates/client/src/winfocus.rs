//! Window focus policy: the game never takes keyboard focus or the foreground by itself.
//!
//! - **Background windows** (`OPENHL_CAPTURE_DIR`, see play.rs `capture_window`): created
//!   unfocused and always-on-bottom; on Windows the window also gets `WS_EX_NOACTIVATE` once it
//!   exists, so nothing can activate, raise or restore it to the foreground (not a stray
//!   `ShowWindow(SW_SHOW)` from a window-flag change in winit, not a click on it, not a taskbar
//!   or minimise/restore chain). A focus gain there is logged as a WARN (it should never happen).
//! - **Players:** when the world becomes playable while the window isn't focused (the player
//!   alt-tabbed away during a long first load), the taskbar entry flashes
//!   (`request_user_attention`) instead of the window grabbing focus. The cursor is never grabbed
//!   while the window is unfocused (camera.rs `cursor_grab`).
//!
//! Nothing in OpenHL sets `Window::focused` (the only way Bevy calls winit's `focus_window`, which
//! on Windows synthesises an Alt press and `SetForegroundWindow`), and shot.rs never restores a
//! background window.

use bevy::prelude::*;
use bevy::window::{PrimaryWindow, WindowFocused};

pub struct WinFocusPlugin;

impl Plugin for WinFocusPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (background_no_activate, attention_when_ready, warn_background_focus, log_window_policy.after(background_no_activate)));
    }
}

/// One line once the native window exists: how this window was created (a normal game window,
/// activatable and brought to the foreground on launch, or a background capture window) and what
/// the OS says about it, so a log answers "could the player click it at all" (owner play-test
/// 2026-10-12: no cursor, no clicks; every agent run before it was a background window).
fn log_window_policy(window: Query<(Entity, &Window), With<PrimaryWindow>>, mut done: Local<bool>, _main: bevy::ecs::system::NonSendMarker) {
    if *done {
        return;
    }
    let Ok((e, w)) = window.single() else { return };
    let Some(native) = with_winit(e, native_summary) else { return };
    *done = true;
    let policy = if background() { "background (OPENHL_CAPTURE_DIR: never activated, always on bottom)" } else { "normal game window (activatable; foreground on launch)" };
    info!("window: policy {policy} | focused {} level {:?} mode {:?} visible {} | native: {native}", w.focused, w.window_level, w.mode, w.visible);
}

#[cfg(windows)]
fn native_summary(w: &winit::window::Window) -> String {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, WS_DISABLED, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    };
    let Ok(h) = w.window_handle() else { return "no window handle".into() };
    let RawWindowHandle::Win32(h) = h.as_raw() else { return "not a Win32 window".into() };
    let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // SAFETY: `hwnd` is the live primary window, owned by this (the main) thread; reads only.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let has = |bit: u32| ex & bit != 0;
        format!(
            "ex-style 0x{ex:x} (noactivate {} transparent-to-mouse {} layered {} topmost {}) disabled {} visible {} foreground {}",
            has(WS_EX_NOACTIVATE),
            has(WS_EX_TRANSPARENT),
            has(WS_EX_LAYERED),
            has(WS_EX_TOPMOST),
            style & WS_DISABLED != 0,
            IsWindowVisible(hwnd) != 0,
            GetForegroundWindow() == hwnd
        )
    }
}

#[cfg(not(windows))]
fn native_summary(_: &winit::window::Window) -> String {
    "n/a".into()
}

/// Dev frame capture / test runs: the window must stay in the background.
pub fn background() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var_os("OPENHL_CAPTURE_DIR").is_some())
}

/// The primary window's winit window, if it exists yet (main thread only: `NonSendMarker`).
fn with_winit<R>(entity: Entity, f: impl FnOnce(&winit::window::Window) -> R) -> Option<R> {
    bevy::winit::WINIT_WINDOWS.with_borrow(|w| w.get_window(entity).map(|w| f(w)))
}

/// Background mode: `WS_EX_NOACTIVATE` on the native window, once.
fn background_no_activate(window: Query<Entity, With<PrimaryWindow>>, mut done: Local<bool>, _main: bevy::ecs::system::NonSendMarker) {
    if *done || !background() {
        return;
    }
    let Ok(e) = window.single() else { return };
    let Some(ok) = with_winit(e, set_no_activate) else { return };
    *done = true;
    if ok {
        info!("window: background window (OPENHL_CAPTURE_DIR): never activated (WS_EX_NOACTIVATE), always on bottom");
    }
}

#[cfg(windows)]
fn set_no_activate(w: &winit::window::Window) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOACTIVATE};
    let Ok(h) = w.window_handle() else { return false };
    let RawWindowHandle::Win32(h) = h.as_raw() else { return false };
    let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // SAFETY: `hwnd` is the live primary window, owned by this (the main) thread.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOACTIVATE as isize);
    }
    true
}

#[cfg(not(windows))]
fn set_no_activate(_: &winit::window::Window) -> bool {
    false
}

/// Players: flash the taskbar entry when the world becomes playable behind other windows.
fn attention_when_ready(
    readiness: Option<Res<crate::loadscreen::Readiness>>,
    window: Query<(Entity, &Window), With<PrimaryWindow>>,
    mut was_playable: Local<bool>,
    _main: bevy::ecs::system::NonSendMarker,
) {
    let playable = readiness.is_some_and(|r| r.playable());
    // Each time a load finishes (the launcher restarts readiness for every session).
    let rose = playable && !*was_playable;
    *was_playable = playable;
    if !rose || background() {
        return;
    }
    let Ok((e, w)) = window.single() else { return };
    if w.focused {
        return;
    }
    if with_winit(e, |w| w.request_user_attention(Some(winit::window::UserAttentionType::Informational))).is_some() {
        info!("window: the world is ready while the window is in the background: taskbar flash (focus left alone)");
    }
}

/// Background mode: a focus gain means something activated the window anyway.
fn warn_background_focus(mut focused: MessageReader<WindowFocused>) {
    for e in focused.read() {
        if e.focused && background() {
            warn!("window: background window gained focus (it should never; the user clicked it, or something activated it)");
        }
    }
}
